//! A Wayland window: fullscreen by its compositor on the phone (sway), a phone-shaped one on a PC.
//!
//! It draws the screen's own pixels: the compositor says the scale in 120ths (wp_fractional_scale_v1), the picture gets that
//! many pixels and wp_viewporter says how large it is; without the two a whole scale. A frame is drawn when the last one's
//! frame callback came; a window nobody sees gets none, and sleeps.

use std::os::fd::AsFd;
use std::time::Duration;

use mship_liquid::geom::{Vec2, vec2};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_region, wl_registry, wl_seat, wl_surface, wl_touch};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_egl::WlEglSurface;
use wayland_protocols::wp::cursor_shape::v1::client::{wp_cursor_shape_device_v1 as shape, wp_cursor_shape_manager_v1::WpCursorShapeManagerV1};
use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1 as fractional};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use super::egl::{Gpu, Losses, Lost};
use super::finger::{Finger, Who};
use super::keys::Keyboard;
use super::pace::Do;
use super::{Options, Stage};
use crate::daemon::Daemon;
use crate::input::Input;

const PLATFORM_WAYLAND: khronos_egl::Enum = 0x31D8;
/// sway's rules, and the GTK shell, know the window by this
pub const APP_ID: &str = "mship-home";

/// How large the window is, in the compositor's units and in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Size {
    logical: (u32, u32),
    /// 120ths; None: the compositor doesn't say
    fraction: Option<u32>,
    whole: u32,
}

impl Size {
    fn px(self) -> (u32, u32) {
        let s = self.fraction.unwrap_or(self.whole * 120) as u64;
        // rounded half up, as the protocol says: one pixel off and the whole picture is blurred
        let p = |l: u32| ((l as u64 * s + 60) / 120).max(1) as u32;
        (p(self.logical.0), p(self.logical.1))
    }

    fn dp(self, x: f64, y: f64, width_dp: f32) -> Vec2 {
        let k = width_dp as f64 / self.logical.0.max(1) as f64;
        vec2((x * k) as f32, (y * k) as f32)
    }
}

struct Window {
    stage: Stage,
    qh: QueueHandle<Window>,
    surface: wl_surface::WlSurface,
    compositor: wl_compositor::WlCompositor,
    viewport: Option<WpViewport>,
    shapes: Option<WpCursorShapeManagerV1>,
    size: Size,
    /// what the next xdg_surface.configure puts into force
    offered: (i32, i32),
    /// its first configure came
    ready: bool,
    /// a frame callback is on its way
    waiting: bool,
    active: bool,
    touch: Option<wl_touch::WlTouch>,
    pointer: Option<wl_pointer::WlPointer>,
    shape: Option<shape::WpCursorShapeDeviceV1>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keys: Keyboard,
    finger: Finger,
    mouse: Vec2,
    closed: bool,
}

pub fn run(daemon: Box<dyn Daemon>, o: &Options) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland compositor to show a window: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Window>(&conn).map_err(|e| format!("Wayland: {e}"))?;
    let qh = queue.handle();
    let lacks = |what: &str, e: wayland_client::globals::BindError| format!("the Wayland compositor has no {what}: {e}");
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=6, ()).map_err(|e| lacks("wl_compositor 4", e))?;
    let base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).map_err(|e| lacks("xdg_wm_base", e))?;
    let _seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).map_err(|e| lacks("wl_seat", e))?;
    // both or none: a fraction can only be shown through a viewport
    let scaling = globals.bind::<WpViewporter, _, _>(&qh, 1..=1, ()).ok().zip(globals.bind::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, ()).ok());
    let surface = compositor.create_surface(&qh, ());
    let viewport = scaling.as_ref().map(|(v, _)| v.get_viewport(&surface, &qh, ()));
    let _fraction = scaling.as_ref().map(|(_, f)| f.get_fractional_scale(&surface, &qh, ()));
    let xdg = base.get_xdg_surface(&surface, &qh, ());
    let top = xdg.get_toplevel(&qh, ());
    top.set_app_id(APP_ID.into());
    top.set_title("mothershipOS".into());
    surface.commit();

    let mut w = Window {
        stage: Stage::new(daemon, o),
        qh: qh.clone(),
        surface: surface.clone(),
        compositor,
        viewport,
        shapes: globals.bind(&qh, 1..=1, ()).ok(),
        size: Size { logical: o.size, fraction: None, whole: 1 },
        offered: (0, 0),
        ready: false,
        waiting: false,
        active: false,
        touch: None,
        pointer: None,
        shape: None,
        keyboard: None,
        keys: Keyboard::new(),
        finger: Finger::default(),
        mouse: Vec2::default(),
        closed: false,
    };
    while !w.ready {
        queue.blocking_dispatch(&mut w).map_err(|e| gone(&conn, &e.to_string()))?;
    }
    let mut glass = Some(Glass::new(&conn, &mut w)?);
    let end = rounds(&conn, &mut queue, &mut w, &mut glass);
    // what was drawn with it goes first, while its context is there
    w.stage.forget();
    end
}

/// The event loop. `glass` is None only after an error.
fn rounds(conn: &Connection, queue: &mut EventQueue<Window>, w: &mut Window, glass: &mut Option<Glass>) -> Result<(), String> {
    let mut losses = Losses::default();
    while !w.closed {
        queue.dispatch_pending(w).map_err(|e| gone(conn, &e.to_string()))?;
        let now = w.stage.now();
        if let Some(i) = w.keys.repeated(now) {
            w.stage.input(i, now);
        }
        match w.stage.turn(!w.waiting) {
            Do::Draw => {
                let Some(g) = glass.as_ref() else { return Err("nothing to draw with".into()) };
                let mut lost = w.picture(g).err();
                while let Some(l) = lost.take() {
                    std::thread::sleep(Duration::from_secs_f64(losses.again(l, w.stage.now())?));
                    w.stage.forget();
                    *glass = None;
                    // the swap that failed brings no frame callback
                    w.waiting = false;
                    match Glass::new(conn, w) {
                        Ok(g) => *glass = Some(g),
                        Err(e) => lost = Some(Lost::ours(e)),
                    }
                }
            }
            Do::Beat => {
                w.beat();
                w.surface.commit();
            }
            Do::Nothing => {}
        }
        // None: events came meanwhile (the swap reads the socket too)
        let Some(read) = queue.prepare_read() else { continue };
        let mut events = libc::POLLIN;
        match conn.flush() {
            Ok(()) => {}
            Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => events |= libc::POLLOUT,
            Err(e) => return Err(gone(conn, &e.to_string())),
        }
        let fd = conn.as_fd();
        if w.stage.sleep(!w.waiting, w.keys.due(), &[(fd, events)])?[0] {
            match read.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(gone(conn, &e.to_string())),
            }
        }
    }
    Ok(())
}

/// What is drawn into: made anew when the GPU was reset.
struct Glass {
    gpu: Gpu,
    target: khronos_egl::Surface,
    native: WlEglSurface,
}

impl Glass {
    /// With a renderer that is ready, and the next picture due.
    fn new(conn: &Connection, w: &mut Window) -> Result<Glass, String> {
        let px = w.size.px();
        // SAFETY: the connection is `run`'s, which outlives every one of these
        let gpu = unsafe { Gpu::new(PLATFORM_WAYLAND, conn.backend().display_ptr().cast(), None) }?;
        let native = WlEglSurface::new(w.surface.id(), px.0 as i32, px.1 as i32).map_err(|e| format!("no window to draw in: {e}"))?;
        // SAFETY: `native` goes after the surface (Drop)
        let target = unsafe { gpu.surface(native.ptr() as *mut _) }?;
        let g = Glass { gpu, target, native };
        w.stage.prepare(|n| g.gpu.proc(n), px)?;
        Ok(g)
    }
}

impl Drop for Glass {
    fn drop(&mut self) {
        self.gpu.close(self.target);
    }
}

fn gone(conn: &Connection, e: &str) -> String {
    match conn.protocol_error() {
        Some(p) => format!("the Wayland compositor refused {}: {}", p.object_interface, p.message),
        None => format!("the Wayland compositor is gone: {e}"),
    }
}

impl Window {
    /// The stage's scene on the screen.
    fn picture(&mut self, g: &Glass) -> Result<(), Lost> {
        let px = self.stage.screen.px;
        if g.native.get_size() != (px.0 as i32, px.1 as i32) {
            g.native.resize(px.0 as i32, px.1 as i32, 0, 0);
        }
        self.stage.draw().map_err(Lost::ours)?;
        self.fit();
        self.beat();
        g.gpu.swap(g.target)
    }

    /// Tell the compositor what the picture that comes now is: its size, its scale, and that nothing shines through.
    fn fit(&self) {
        let (w, h) = self.size.logical;
        match &self.viewport {
            Some(v) => v.set_destination(w as i32, h as i32),
            None => self.surface.set_buffer_scale(self.size.whole as i32),
        }
        let r = self.compositor.create_region(&self.qh, ());
        r.add(0, 0, w as i32, h as i32);
        self.surface.set_opaque_region(Some(&r));
        r.destroy();
    }

    fn beat(&mut self) {
        self.surface.frame(&self.qh, ());
        self.waiting = true;
    }

    fn resized(&mut self) {
        self.stage.resize(self.size.px());
    }

    fn at(&self, x: f64, y: f64) -> Vec2 {
        self.size.dp(x, y, self.stage.theme.layout.width_dp)
    }

    fn inputs(&mut self, i: impl IntoIterator<Item = Input>, ms: u32) {
        let at = self.stage.now() - age(monotonic_ms(), ms);
        i.into_iter().for_each(|i| self.stage.input(i, at));
    }
}

/// How long ago (s) an event of this time was. Compositors stamp with the monotonic clock's milliseconds, but nothing says so:
/// what can't be is taken as now.
fn age(now_ms: u32, ms: u32) -> f64 {
    let d = now_ms.wrapping_sub(ms);
    if d < 500 { d as f64 / 1000.0 } else { 0.0 }
}

fn monotonic_ms() -> u32 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    (t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000) as u32
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Window {
    fn event(w: &mut Self, _: &xdg_toplevel::XdgToplevel, e: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            xdg_toplevel::Event::Configure { width, height, states } => {
                w.offered = (width, height);
                let active = states.as_chunks::<4>().0.iter().any(|s| u32::from_ne_bytes(*s) == xdg_toplevel::State::Activated as u32);
                if active && !w.active {
                    w.stage.focused();
                }
                w.active = active;
            }
            xdg_toplevel::Event::Close => w.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Window {
    fn event(w: &mut Self, s: &xdg_surface::XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = e {
            s.ack_configure(serial);
            // 0: as we like
            if let (Ok(x @ 1..), Ok(y @ 1..)) = (u32::try_from(w.offered.0), u32::try_from(w.offered.1)) {
                w.size.logical = (x, y);
            }
            w.ready = true;
            w.resized();
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Window {
    fn event(_: &mut Self, b: &xdg_wm_base::XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            b.pong(serial);
        }
    }
}

impl Dispatch<fractional::WpFractionalScaleV1, ()> for Window {
    fn event(w: &mut Self, _: &fractional::WpFractionalScaleV1, e: fractional::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let fractional::Event::PreferredScale { scale } = e {
            w.size.fraction = Some(scale.max(1));
            w.resized();
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for Window {
    fn event(w: &mut Self, _: &wl_surface::WlSurface, e: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_surface::Event::PreferredBufferScale { factor } = e {
            w.size.whole = factor.max(1) as u32;
            w.resized();
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Window {
    fn event(w: &mut Self, _: &wl_callback::WlCallback, e: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = e {
            w.waiting = false;
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Window {
    fn event(w: &mut Self, s: &wl_seat::WlSeat, e: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = e else { return };
        let old = s.version() < 3; // no release before version 3
        // they come and go: the touchscreen is lent to VMs, wvkbd is a keyboard once it runs
        if c.contains(wl_seat::Capability::Touch) != w.touch.is_some() {
            match w.touch.take() {
                Some(t) => {
                    if !old {
                        t.release();
                    }
                    let i = w.finger.cancel();
                    w.inputs(i, 0);
                }
                None => w.touch = Some(s.get_touch(qh, ())),
            }
        }
        if c.contains(wl_seat::Capability::Pointer) != w.pointer.is_some() {
            if let Some(d) = w.shape.take() {
                d.destroy();
            }
            match w.pointer.take() {
                Some(p) if !old => p.release(),
                Some(_) => {}
                None => {
                    let p = s.get_pointer(qh, ());
                    w.shape = w.shapes.as_ref().map(|m| m.get_pointer(&p, qh, ()));
                    w.pointer = Some(p);
                }
            }
        }
        if c.contains(wl_seat::Capability::Keyboard) != w.keyboard.is_some() {
            w.keys.leave();
            match w.keyboard.take() {
                Some(k) if !old => k.release(),
                Some(_) => {}
                None => w.keyboard = Some(s.get_keyboard(qh, ())),
            }
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for Window {
    fn event(w: &mut Self, _: &wl_touch::WlTouch, e: wl_touch::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            wl_touch::Event::Down { time, id, x, y, .. } => {
                let i = w.finger.down(Who::Touch(id), w.at(x, y));
                w.inputs(i, time);
            }
            wl_touch::Event::Motion { time, id, x, y } => {
                let i = w.finger.moved(Who::Touch(id), w.at(x, y));
                w.inputs(i, time);
            }
            wl_touch::Event::Up { time, id, .. } => {
                let i = w.finger.up(Who::Touch(id));
                w.inputs(i, time);
            }
            wl_touch::Event::Cancel => {
                let i = w.finger.cancel();
                w.inputs(i, 0);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Window {
    fn event(w: &mut Self, _: &wl_pointer::WlPointer, e: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        const LEFT: u32 = 0x110;
        match e {
            wl_pointer::Event::Enter { serial, surface_x, surface_y, .. } => {
                w.mouse = w.at(surface_x, surface_y);
                if let Some(s) = &w.shape {
                    s.set_shape(serial, shape::Shape::Default);
                }
            }
            wl_pointer::Event::Motion { time, surface_x, surface_y } => {
                w.mouse = w.at(surface_x, surface_y);
                let i = w.finger.moved(Who::Mouse, w.mouse);
                w.inputs(i, time);
            }
            wl_pointer::Event::Button { time, button: LEFT, state: WEnum::Value(s), .. } => {
                let i = if s == wl_pointer::ButtonState::Pressed { w.finger.down(Who::Mouse, w.mouse) } else { w.finger.up(Who::Mouse).into_iter().collect() };
                w.inputs(i, time);
            }
            wl_pointer::Event::Axis { time, axis: WEnum::Value(wl_pointer::Axis::VerticalScroll), value } => {
                let down = w.at(0.0, value).y;
                w.inputs([Input::Wheel(w.mouse, down)], time);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Window {
    fn event(w: &mut Self, _: &wl_keyboard::WlKeyboard, e: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } => w.keys.keymap(fd, size),
            wl_keyboard::Event::RepeatInfo { rate, delay } => w.keys.repeat(rate, delay),
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => w.keys.mods(mods_depressed, mods_latched, mods_locked, group),
            wl_keyboard::Event::Key { time, key, state: WEnum::Value(s), .. } => {
                let i = w.keys.key(key, s == wl_keyboard::KeyState::Pressed, w.stage.now());
                w.inputs(i, time);
            }
            wl_keyboard::Event::Leave { .. } => w.keys.leave(),
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Window {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_noop!(Window: ignore wl_compositor::WlCompositor);
delegate_noop!(Window: ignore wl_region::WlRegion);
delegate_noop!(Window: ignore WpViewporter);
delegate_noop!(Window: ignore WpViewport);
delegate_noop!(Window: ignore WpFractionalScaleManagerV1);
delegate_noop!(Window: ignore WpCursorShapeManagerV1);
delegate_noop!(Window: ignore shape::WpCursorShapeDeviceV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_has_the_screens_own_pixels() {
        let s = Size { logical: (540, 1080), fraction: Some(240), whole: 1 };
        assert_eq!(s.px(), (1080, 2160)); // polaris
        // the nio at 2.75: sway makes the window 392.7 wide, rounded
        assert_eq!(Size { logical: (393, 916), fraction: Some(330), whole: 1 }.px(), (1081, 2519));
        // half pixels round up
        assert_eq!(Size { logical: (101, 99), fraction: Some(180), whole: 1 }.px(), (152, 149));
        // without fractions a whole scale; a fraction counts more
        assert_eq!(Size { logical: (100, 50), fraction: None, whole: 2 }.px(), (200, 100));
        assert_eq!(Size { logical: (100, 50), fraction: Some(150), whole: 2 }.px(), (125, 63));
    }

    #[test]
    fn a_touch_is_in_dp_at_any_scale() {
        let s = Size { logical: (540, 1080), fraction: Some(240), whole: 1 };
        let p = s.dp(270.0, 1080.0, 393.0);
        assert!((p.x - 196.5).abs() < 0.001 && (p.y - 786.0).abs() < 0.001, "{p:?}");
    }

    #[test]
    fn an_events_time_counts_when_it_can_be_true() {
        assert_eq!(age(1000, 992), 0.008);
        // over the end of 32 bits
        assert_eq!(age(3, u32::MAX - 4), 0.008);
        // another clock, or a time to come
        assert_eq!((age(1000, 0), age(1000, 1001)), (0.0, 0.0));
    }
}
