//! The GPU's context (EGL, OpenGL ES 3) for a window of whatever native kind.

use std::ffi::c_void;

use khronos_egl as egl;

pub type Api = egl::Instance<egl::Static>;

/// EGL_EXT_present_opaque: the window's alpha says nothing
const PRESENT_OPAQUE: egl::Int = 0x31DF;
/// EGL_IMG_context_priority
const PRIORITY: egl::Int = 0x3100;
const PRIORITY_HIGH: egl::Int = 0x3101;
/// EGL_EXT_create_context_robustness
const RESET_STRATEGY: egl::Int = 0x3138;
const LOSE_CONTEXT: egl::Int = 0x31BF;

pub struct Gpu {
    pub api: Api,
    pub display: egl::Display,
    config: egl::Config,
    context: egl::Context,
    opaque: bool,
    /// glGetGraphicsResetStatus, where a reset of the GPU is told
    status: Option<extern "system" fn() -> u32>,
}

impl Gpu {
    /// `platform`: EGL_PLATFORM_*; `native`: its display. `format`: the config's native format (GBM needs exactly one).
    ///
    /// # Safety
    /// `native` has to be that platform's display and outlive this.
    pub unsafe fn new(platform: egl::Enum, native: *mut c_void, format: Option<egl::Int>) -> Result<Gpu, String> {
        let api = Api::new(egl::Static);
        let no = |what: &str, e: egl::Error| format!("no GPU: {what}: {e}");
        let display = unsafe { api.get_platform_display(platform, native, &[egl::ATTRIB_NONE]) }.map_err(|e| no("EGL has no display", e))?;
        api.initialize(display).map_err(|e| no("EGL doesn't start", e))?;
        api.bind_api(egl::OPENGL_ES_API).map_err(|e| no("OpenGL ES", e))?;
        #[rustfmt::skip]
        let want = [
            egl::SURFACE_TYPE, egl::WINDOW_BIT, egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT,
            egl::RED_SIZE, 8, egl::GREEN_SIZE, 8, egl::BLUE_SIZE, 8, egl::ALPHA_SIZE, 8, egl::STENCIL_SIZE, 8, egl::NONE,
        ];
        let mut configs = Vec::with_capacity(256);
        api.choose_config(display, &want, &mut configs).map_err(|e| no("its formats", e))?;
        let fits = |c: &egl::Config| {
            let is = |a, v| api.get_config_attrib(display, *c, a).is_ok_and(|x| x == v);
            // "8" asks for at least 8: no 10-bit ones
            is(egl::RED_SIZE, 8) && is(egl::ALPHA_SIZE, 8) && format.is_none_or(|f| is(egl::NATIVE_VISUAL_ID, f))
        };
        let config = configs.iter().copied().find(fits).ok_or("no GPU: no window format with 8 bits a colour and a stencil")?;
        let ext = api.query_string(Some(display), egl::EXTENSIONS).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let has = |e: &str| ext.split(' ').any(|x| x == e);
        let mut attrs = vec![egl::CONTEXT_MAJOR_VERSION, 3, egl::CONTEXT_MINOR_VERSION, 0];
        if has("EGL_IMG_context_priority") {
            // a VM that keeps the GPU busy must not make the phone's own screen stutter
            attrs.extend([PRIORITY, PRIORITY_HIGH]);
        }
        let told = has("EGL_EXT_create_context_robustness");
        if told {
            // without it Mesa draws on with a context whose memory is gone, or ends the program
            attrs.extend([RESET_STRATEGY, LOSE_CONTEXT]);
        }
        attrs.push(egl::NONE);
        let context = api.create_context(display, config, None, &attrs).map_err(|e| no("OpenGL ES 3", e))?;
        let names = ["glGetGraphicsResetStatus", "glGetGraphicsResetStatusKHR", "glGetGraphicsResetStatusEXT"];
        let status = names.iter().find_map(|n| api.get_proc_address(n)).filter(|_| told);
        // SAFETY: the three have this one signature
        let status = status.map(|f| unsafe { std::mem::transmute::<extern "system" fn(), extern "system" fn() -> u32>(f) });
        Ok(Gpu { api, display, config, context, opaque: has("EGL_EXT_present_opaque"), status })
    }

    /// A window's surface, current from now on.
    ///
    /// # Safety
    /// `window` has to be the platform's native window and outlive the surface.
    pub unsafe fn surface(&self, window: *mut c_void) -> Result<egl::Surface, String> {
        let attrs = if self.opaque { vec![PRESENT_OPAQUE, 1, egl::NONE] } else { vec![egl::NONE] };
        let s = unsafe { self.api.create_window_surface(self.display, self.config, window, Some(&attrs)) }.map_err(|e| format!("no surface to draw on: {e}"))?;
        self.api.make_current(self.display, Some(s), Some(s), Some(self.context)).map_err(|e| format!("the GPU's context: {e}"))?;
        // the backend waits for the refresh itself: a swap never blocks
        self.api.swap_interval(self.display, 0).map_err(|e| format!("swap interval: {e}"))?;
        Ok(s)
    }

    pub fn proc(&self, name: &str) -> *const c_void {
        self.api.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const c_void)
    }

    /// The picture to the window. An error, also when the GPU was reset: everything made with this has to be made anew.
    pub fn swap(&self, s: egl::Surface) -> Result<(), Lost> {
        self.api.swap_buffers(self.display, s).map_err(|e| Lost::ours(format!("the picture doesn't get on the screen: {e}")))?;
        match self.status.map_or(0, |f| f()) {
            0 => Ok(()),
            // GL_INNOCENT_CONTEXT_RESET: a VM hung it
            0x8254 => Err(Lost { why: "the GPU was reset because of another program".into(), ours: false }),
            n => Err(Lost::ours(format!("the GPU was reset ({n:#x})"))),
        }
    }

    /// The surface's end, before its native window's.
    pub fn close(&self, s: egl::Surface) {
        let _ = self.api.make_current(self.display, None, None, None);
        let _ = self.api.destroy_surface(self.display, s);
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        let _ = self.api.make_current(self.display, None, None, None);
        let _ = self.api.destroy_context(self.display, self.context);
        // the next one opens the GPU again
        let _ = self.api.terminate(self.display);
    }
}

/// The GPU's context is of no use any more.
#[derive(Debug, PartialEq)]
pub struct Lost {
    pub why: String,
    /// it can be our fault: counted
    pub ours: bool,
}

impl Lost {
    pub fn ours(why: String) -> Lost {
        Lost { why, ours: true }
    }
}

/// How often the GPU was lost lately: a few times it is worth to begin anew, then something else is wrong.
#[derive(Debug, Default)]
pub struct Losses(Vec<f64>);

impl Losses {
    const TRIES: usize = 5;
    const WITHIN_S: f64 = 30.0;

    /// How long to wait (s) before the next try; the error when there is none.
    pub fn again(&mut self, l: Lost, now: f64) -> Result<f64, String> {
        self.0.retain(|t| now - t < Self::WITHIN_S);
        if l.ours {
            self.0.push(now);
        }
        if self.0.len() > Self::TRIES {
            return Err(format!("{} ({} times in {} s)", l.why, self.0.len(), Self::WITHIN_S));
        }
        log::error!("{}: beginning anew", l.why);
        Ok(0.1 * self.0.len().saturating_sub(1) as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_gpu_is_tried_a_few_times() {
        let mut l = Losses::default();
        let ours = || Lost::ours("gone".into());
        assert_eq!(l.again(ours(), 1.0), Ok(0.0)); // at once
        assert!((2..=5).all(|i| l.again(ours(), i as f64).is_ok_and(|w| w > 0.0)));
        // a VM that hangs the GPU again and again doesn't take the home screen with it
        assert!((0..50).all(|_| l.again(Lost { why: "a VM".into(), ours: false }, 5.5).is_ok()));
        assert_eq!(l.again(ours(), 6.0), Err("gone (6 times in 30 s)".into()));
        // long ago is forgotten
        assert_eq!(l.again(ours(), 100.0), Ok(0.0));
    }
}
