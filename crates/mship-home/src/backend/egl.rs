//! The GPU's context (EGL, OpenGL ES 3) for a window of whatever native kind.

use std::ffi::c_void;

use khronos_egl as egl;

pub type Api = egl::Instance<egl::Static>;

/// EGL_EXT_present_opaque: the window's alpha says nothing
const PRESENT_OPAQUE: egl::Int = 0x31DF;
/// EGL_IMG_context_priority
const PRIORITY: egl::Int = 0x3100;
const PRIORITY_HIGH: egl::Int = 0x3101;

pub struct Gpu {
    pub api: Api,
    pub display: egl::Display,
    config: egl::Config,
    context: egl::Context,
    opaque: bool,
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
        attrs.push(egl::NONE);
        let context = api.create_context(display, config, None, &attrs).map_err(|e| no("OpenGL ES 3", e))?;
        Ok(Gpu { api, display, config, context, opaque: has("EGL_EXT_present_opaque") })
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

    pub fn swap(&self, s: egl::Surface) -> Result<(), String> {
        self.api.swap_buffers(self.display, s).map_err(|e| format!("the picture doesn't get on the screen: {e}"))
    }
}
