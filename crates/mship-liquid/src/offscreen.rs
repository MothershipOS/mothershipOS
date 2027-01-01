//! A GL context without any window or display server (EGL surfaceless), and its frames as pixels: pictures, recordings, tests.

use std::ffi::c_void;
use std::path::Path;

use khronos_egl as egl;
use skia_safe::{AlphaType, ColorType, Data, EncodedImageFormat, ImageInfo};

use crate::render::Renderer;
use crate::scene::Scene;
use crate::theme::Theme;

const SURFACELESS_MESA: egl::Enum = 0x31DD;
const FRAMEBUFFER: u32 = 0x8D40;
const RENDERBUFFER: u32 = 0x8D41;
const RGBA8: u32 = 0x8058;

/// An EGL context of its own, current in the thread that made it.
pub struct Context {
    display: egl::Display,
    context: egl::Context,
}

impl Context {
    pub fn new() -> Result<Context, String> {
        let e = &egl::API;
        let fail = |what: &str, err: egl::Error| format!("EGL: {what}: {err}");
        // the surfaceless platform needs no display server; a driver without it may still offer its default display
        let display = unsafe { e.get_platform_display(SURFACELESS_MESA, egl::DEFAULT_DISPLAY, &[egl::ATTRIB_NONE]) }
            .ok()
            .filter(|d| e.initialize(*d).is_ok())
            .or_else(|| unsafe { e.get_display(egl::DEFAULT_DISPLAY) }.filter(|d| e.initialize(*d).is_ok()))
            .ok_or("EGL: no display")?;
        e.bind_api(egl::OPENGL_ES_API).map_err(|x| fail("GLES", x))?;
        let want = [egl::SURFACE_TYPE, 0, egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT, egl::NONE];
        let config = e.choose_first_config(display, &want).map_err(|x| fail("config", x))?.ok_or("EGL: no config for GLES 3")?;
        let context = e
            .create_context(display, config, None, &[egl::CONTEXT_MAJOR_VERSION, 3, egl::CONTEXT_MINOR_VERSION, 0, egl::NONE])
            .map_err(|x| fail("context", x))?;
        let c = Context { display, context };
        c.make_current()?;
        Ok(c)
    }

    fn make_current(&self) -> Result<(), String> {
        egl::API.make_current(self.display, None, None, Some(self.context)).map_err(|e| format!("EGL: make current: {e}"))
    }

    /// For [`Renderer::new`].
    pub fn load(name: &str) -> *const c_void {
        egl::API.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const c_void)
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // the display stays: other contexts of this process may use it
        let _ = egl::API.make_current(self.display, None, None, None);
        let _ = egl::API.destroy_context(self.display, self.context);
    }
}

/// A renderer and a framebuffer of any size, without a window. There can be several in a thread; who calls the `renderer` itself
/// has to do so with the one made or used last.
pub struct Offscreen {
    // dropped before its context
    pub renderer: Renderer,
    px: (u32, u32),
    fbo: u32,
    context: Context,
}

impl Drop for Offscreen {
    fn drop(&mut self) {
        // the renderer frees its textures: not those of another one that was used last
        let _ = self.context.make_current();
    }
}

impl Offscreen {
    pub fn new(px: (u32, u32)) -> Result<Offscreen, String> {
        let context = Context::new()?;
        let renderer = Renderer::new(Context::load)?;
        let fbo = framebuffer(px)?;
        Ok(Offscreen { renderer, px, fbo, context })
    }

    pub fn px(&self) -> (u32, u32) {
        self.px
    }

    /// As [`Renderer::draw`].
    pub fn draw(&mut self, scene: &Scene, theme: &Theme, now: f64) -> Result<bool, String> {
        self.context.make_current()?;
        self.renderer.draw(scene, theme, self.fbo, self.px, now)
    }

    /// The last frame: RGBA, 8 bits each, the top row first.
    pub fn pixels(&mut self) -> Vec<u8> {
        let (w, h) = (self.px.0 as usize, self.px.1 as usize);
        let mut up = vec![0u8; w * h * 4];
        self.context.make_current().expect("its own context");
        unsafe {
            gl::<extern "C" fn(u32, u32)>("glBindFramebuffer")(FRAMEBUFFER, self.fbo);
            gl::<extern "C" fn(u32, i32)>("glPixelStorei")(0x0D05, 1);
            gl::<extern "C" fn(u32, u32)>("glBindBuffer")(0x88EB, 0);
            gl::<extern "C" fn(i32, i32, i32, i32, u32, u32, *mut u8)>("glReadPixels")(0, 0, w as i32, h as i32, 0x1908, 0x1401, up.as_mut_ptr());
        }
        up.chunks_exact(w * 4).rev().flatten().copied().collect()
    }

    /// The last frame as a PNG.
    pub fn png(&mut self) -> Result<Vec<u8>, String> {
        png(self.px, &self.pixels())
    }

    pub fn save(&mut self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        std::fs::write(path, self.png()?).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// RGBA pixels (the top row first) as a PNG.
pub fn png(px: (u32, u32), rgba: &[u8]) -> Result<Vec<u8>, String> {
    let info = ImageInfo::new((px.0 as i32, px.1 as i32), ColorType::RGBA8888, AlphaType::Opaque, None);
    let image = skia_safe::images::raster_from_data(&info, Data::new_copy(rgba), px.0 as usize * 4).ok_or("PNG: wrong size")?;
    Ok(image.encode(None, EncodedImageFormat::PNG, None).ok_or("PNG: not written")?.as_bytes().to_vec())
}

fn framebuffer(px: (u32, u32)) -> Result<u32, String> {
    let (mut fbo, mut rb) = (0, 0);
    let status = unsafe {
        gl::<extern "C" fn(i32, *mut u32)>("glGenRenderbuffers")(1, &mut rb);
        gl::<extern "C" fn(u32, u32)>("glBindRenderbuffer")(RENDERBUFFER, rb);
        gl::<extern "C" fn(u32, u32, i32, i32)>("glRenderbufferStorage")(RENDERBUFFER, RGBA8, px.0.max(1) as i32, px.1.max(1) as i32);
        gl::<extern "C" fn(i32, *mut u32)>("glGenFramebuffers")(1, &mut fbo);
        gl::<extern "C" fn(u32, u32)>("glBindFramebuffer")(FRAMEBUFFER, fbo);
        gl::<extern "C" fn(u32, u32, u32, u32)>("glFramebufferRenderbuffer")(FRAMEBUFFER, 0x8CE0, RENDERBUFFER, rb);
        gl::<extern "C" fn(u32) -> u32>("glCheckFramebufferStatus")(FRAMEBUFFER)
    };
    if status == 0x8CD5 { Ok(fbo) } else { Err(format!("a framebuffer of {} x {} is not complete ({status:#x})", px.0, px.1)) }
}

/// A GL function as `F`, its type in the GLES 3.0 headers.
unsafe fn gl<F: Copy>(name: &str) -> F {
    let p = Context::load(name);
    assert!(!p.is_null(), "GLES 3 without {name}");
    unsafe { std::mem::transmute_copy(&p) }
}
