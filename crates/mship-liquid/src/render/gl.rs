//! What Skia doesn't tell: the GL's name, how many programs it links and how much it draws, and times on the GPU.

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

thread_local! {
    /// Programs made since the start: an animation that makes one stutters. A GL context belongs to one thread, so do these.
    pub static PROGRAMS: Cell<u64> = const { Cell::new(0) };
    pub static DRAWS: Cell<u64> = const { Cell::new(0) };
}

macro_rules! counted {
    ($($real:ident $mine:ident $count:ident ($($a:ident: $t:ty),*);)*) => {
        $(static $real: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn $mine($($a: $t),*) {
            $count.set($count.get() + 1);
            // only ever called through the pointer `count` gave out after it had kept the real one
            unsafe { std::mem::transmute::<usize, extern "C" fn($($t),*)>($real.load(Relaxed))($($a),*) }
        })*
        /// `f`, or ours in its place that counts and calls it.
        pub fn count(name: &str, f: *const c_void) -> *const c_void {
            if f.is_null() {
                return f;
            }
            match name.strip_prefix("gl").unwrap_or("") {
                $(stringify!($mine) => { $real.store(f as usize, Relaxed); $mine as *const c_void })*
                _ => f,
            }
        }
    };
}
#[allow(non_snake_case, non_upper_case_globals)]
mod counted {
    use super::*;
    counted! {
        LINK LinkProgram PROGRAMS (p: u32);
        BINARY ProgramBinary PROGRAMS (p: u32, format: u32, data: *const c_void, n: i32);
        ARRAYS DrawArrays DRAWS (mode: u32, first: i32, n: i32);
        ELEMENTS DrawElements DRAWS (mode: u32, n: i32, ty: u32, at: *const c_void);
        RANGE DrawRangeElements DRAWS (mode: u32, a: u32, b: u32, n: i32, ty: u32, at: *const c_void);
        ARRAYS_I DrawArraysInstanced DRAWS (mode: u32, first: i32, n: i32, times: i32);
        ELEMENTS_I DrawElementsInstanced DRAWS (mode: u32, n: i32, ty: u32, at: *const c_void, times: i32);
    }
}
pub use counted::count;

const TIME_ELAPSED: u32 = 0x88BF;
const RESULT: u32 = 0x8866;
const RESULT_AVAILABLE: u32 = 0x8867;
const GPU_DISJOINT: u32 = 0x8FBB;

pub struct Gl {
    pub renderer: String,
    pub version: String,
    timer: Option<Timer>,
    /// whole frames are timed too, without waiting for them (`MSHIP_GPU_TIME=1`)
    frames: bool,
}

struct Timer {
    gen_queries: extern "C" fn(i32, *mut u32),
    begin: extern "C" fn(u32, u32),
    end: extern "C" fn(u32),
    result: extern "C" fn(u32, u32, *mut u64),
    get: extern "C" fn(u32, *mut i32),
    free: Vec<u32>,
    running: Vec<(&'static str, u32)>,
    there: extern "C" fn(u32, u32, *mut u32),
    open: Option<u32>,
    frames: VecDeque<u32>,
}

impl Gl {
    pub fn new(load: &mut impl FnMut(&str) -> *const c_void) -> Result<Gl, String> {
        let p = load("glGetString");
        if p.is_null() {
            return Err("no GL: glGetString is missing".into());
        }
        let get = unsafe { std::mem::transmute::<*const c_void, extern "C" fn(u32) -> *const c_char>(p) };
        let text = |what: u32| {
            let s = get(what);
            if s.is_null() { String::new() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned() }
        };
        let (renderer, version, extensions) = (text(0x1F01), text(0x1F02), text(0x1F03));
        if renderer.is_empty() {
            return Err("no GL context is current".into());
        }
        let timer = extensions.contains("GL_EXT_disjoint_timer_query").then(|| Timer::new(load)).flatten();
        let frames = timer.is_some() && std::env::var_os("MSHIP_GPU_TIME").is_some_and(|v| v == "1");
        Ok(Gl { renderer, version, timer, frames })
    }

    /// A GL that draws with the CPU.
    pub fn is_software(&self) -> bool {
        let r = self.renderer.to_lowercase();
        ["llvmpipe", "softpipe", "swrast", "swiftshader", "software"].iter().any(|s| r.contains(s))
    }

    pub fn can_time(&self) -> bool {
        self.timer.is_some()
    }

    /// What is drawn from here to [`Gl::end`] is timed. Skia has to be flushed before both.
    pub fn begin(&mut self, name: &'static str) {
        let Some(t) = &mut self.timer else { return };
        let q = t.query();
        (t.begin)(TIME_ELAPSED, q);
        t.running.push((name, q));
    }

    pub fn end(&mut self) {
        if let Some(t) = &self.timer {
            (t.end)(TIME_ELAPSED);
        }
    }

    /// Time all until [`Gl::end_frame`]. `passes`: they are timed themselves, and two at once don't go.
    pub fn begin_frame(&mut self, passes: bool) {
        let Some(t) = self.timer.as_mut().filter(|t| self.frames && !passes && t.frames.len() < 8) else { return };
        let q = t.query();
        (t.begin)(TIME_ELAPSED, q);
        t.open = Some(q);
    }

    pub fn end_frame(&mut self) {
        if let Some(t) = &mut self.timer
            && let Some(q) = t.open.take()
        {
            (t.end)(TIME_ELAPSED);
            t.frames.push_back(q);
        }
    }

    /// The frames whose times have come (ms).
    pub fn frames(&mut self, to: &mut Vec<f32>) {
        let Some(t) = &mut self.timer else { return };
        while let Some(&q) = t.frames.front() {
            let (mut there, mut ns) = (0, 0u64);
            (t.there)(q, RESULT_AVAILABLE, &mut there);
            if there == 0 {
                return;
            }
            (t.result)(q, RESULT, &mut ns);
            to.push(ns as f32 / 1e6);
            t.frames.pop_front();
            t.free.push(q);
        }
    }

    /// The passes since the last call, in ms. Waits for the GPU. None: the GPU's clock changed meanwhile, they mean nothing.
    pub fn times(&mut self) -> Option<Vec<(&'static str, f32)>> {
        let t = self.timer.as_mut()?;
        let mut v = vec![];
        for (name, q) in t.running.drain(..) {
            let mut ns = 0u64;
            (t.result)(q, RESULT, &mut ns);
            v.push((name, ns as f32 / 1e6));
            t.free.push(q);
        }
        let mut disjoint = 0;
        (t.get)(GPU_DISJOINT, &mut disjoint);
        (disjoint == 0).then_some(v)
    }
}

impl Timer {
    fn query(&mut self) -> u32 {
        self.free.pop().unwrap_or_else(|| {
            let mut q = 0;
            (self.gen_queries)(1, &mut q);
            q
        })
    }

    fn new(load: &mut impl FnMut(&str) -> *const c_void) -> Option<Timer> {
        let mut f = |n: &str| Some(load(n)).filter(|p| !p.is_null());
        // the types are the extension's
        unsafe {
            Some(Timer {
                gen_queries: std::mem::transmute::<*const c_void, extern "C" fn(i32, *mut u32)>(f("glGenQueriesEXT")?),
                begin: std::mem::transmute::<*const c_void, extern "C" fn(u32, u32)>(f("glBeginQueryEXT")?),
                end: std::mem::transmute::<*const c_void, extern "C" fn(u32)>(f("glEndQueryEXT")?),
                result: std::mem::transmute::<*const c_void, extern "C" fn(u32, u32, *mut u64)>(f("glGetQueryObjectui64vEXT")?),
                get: std::mem::transmute::<*const c_void, extern "C" fn(u32, *mut i32)>(f("glGetIntegerv")?),
                free: vec![],
                running: vec![],
                there: std::mem::transmute::<*const c_void, extern "C" fn(u32, u32, *mut u32)>(f("glGetQueryObjectuivEXT")?),
                open: None,
                frames: VecDeque::new(),
            })
        }
    }
}
