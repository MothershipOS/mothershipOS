//! mship-presenter: the mothershipOS VM display presenter. It shows a VM on a display through a DRM lease.
//!
//! `mship-presenter <socket path>`
//! - the display: the one the VM's display handles name (MSHIP_VM_DIR's display.held, written by mothershipd's
//!   handover; mship_core::device::vm_output): the external display while the VM holds display-ext and a monitor is
//!   connected, else the panel while it holds display. Followed as it changes (a handle given or taken, a monitor
//!   plugged or unplugged). Without MSHIP_VM_DIR: MSHIP_VM_OUTPUT=<connector>, else the panel
//! - MSHIP_VM_MODE=<W>x<H>: preferred mode on it (highest refresh of that size), when the display has it
//! - MSHIP_VM_PRESENT: "zerocopy" = scan out the guest's own buffers; "copy" = scan out a GPU copy of each frame.
//!   A guest whose flips complete at once (stock virtio-gpu has no real vblank) draws its next frame into the buffer
//!   still on screen: half-drawn frames flash. The copy can't be touched. Default: zero copy, and copies for a while
//!   when the guest is seen drawing into buffers on screen again and again (a GPU write pending on one as the next frame
//!   replaces it; `copying`); guests that fence their flushes (guest/drivers/virtio_gpu) do so only after a frame that
//!   took longer than they wait
//! - MSHIP_VM_DISPLAY_STATS=1: once a second the frames, and how many reached the display unfinished ("unfinished")
//!   or were drawn into while on screen ("overdrawn")
//!
//! crosvm (`--wayland-sock=<socket path>`) sees a minimal Wayland compositor (compositor, subcompositor, shm,
//! linux-dmabuf, xdg-shell, seat) and draws its virtio-gpu scanout into one toplevel, configured fullscreen at the
//! leased mode's size. The presenter is also a client of sway's wp_drm_lease_device_v1: whenever sway offers the
//! display (`swaymsg lease_output DSI-1 on`, done by mothershipd when the VM gets it) it takes the lease and
//! page-flips the VM's frames on the leased CRTC/plane with atomic KMS, pacing the guest with real vsync (frame
//! callbacks complete on page flip). When sway revokes the lease the display goes back to sway and frames are just
//! dropped. The guest's display power drives the display: off = CRTC off (panel and backlight off, the newest frame
//! kept), on = modeset + that frame. The launcher writes the guest's word (GUEST_POWER) and sends SIGHUP; mothershipd
//! sends SIGUSR1 (off) and SIGUSR2 (on) when a VM's mship.power vote says its screen is off or the VM sleeps.
//!
//! What it saw of the display (lease, frames, the guest's screen) is in `<vm dir>/display.state` for mothershipd's handover
//! states.
//!
//! Frames: client dmabufs are scanned out directly (or copied, MSHIP_VM_PRESENT=copy), wl_shm frames are copied
//! into dumb buffers.

mod copying;
mod kms;
mod lease;
mod report;

use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use drm::control::framebuffer;
use smithay::backend::allocator::dmabuf::{AsDmabuf, Dmabuf};
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Buffer as _, Fourcc, Modifier};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::gles::{GlesError, GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Frame as _, ImportDma, ImportMemWl, Renderer};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::signals::{Signal, Signals};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_seat::WlSeat, wl_surface::WlSurface};
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, ListeningSocket};
use smithay::utils::{Rectangle, Serial, Size, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes, with_states};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier, get_dmabuf};
use smithay::wayland::shell::xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState, XdgToplevelSurfaceData};
use smithay::wayland::shm::{ShmHandler, ShmState, with_buffer_contents};
use smithay::{delegate_compositor, delegate_dmabuf, delegate_seat, delegate_shm, delegate_xdg_shell};

use copying::{Auto, Copying};
use kms::{Commit, Kms, Planes};
use mship_core::handle::{DISPLAY_STATE, GUEST_POWER, Progress, Report, Seen};

pub fn log(msg: impl AsRef<str>) {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    eprintln!("{:02}:{:02}:{:02} {}", t / 3600 % 24, t / 60 % 60, t % 60, msg.as_ref());
}

/// copy mode: own scanout buffers the guest frames are drawn into
const COPIES: usize = 3;

struct CopySlot {
    _bo: GbmBuffer,
    dmabuf: Dmabuf,
    fb: Option<framebuffer::Handle>,
}

/// What is (or goes) on screen.
enum Scan {
    None,
    /// one of ours a shm frame was copied into
    Dumb(framebuffer::Handle),
    /// a client dmabuf scanned out directly (held until replaced)
    Client(WlBuffer, framebuffer::Handle),
    Copy(usize),
}

/// The guest's screen. Each of these alone keeps it off: a guest whose screen is off may still set up its display (a
/// new window), and that must not light the panel.
#[derive(Clone, Copy, Default)]
struct Screen {
    /// its own word (mship.display-power)
    off: bool,
    /// the host switched the VM's display off (SIGUSR1), until it switches it on (SIGUSR2) or the guest shows anew
    host_off: bool,
    /// it blanked its display (crosvm closed its window), until it shows a frame again
    blanked: bool,
}

impl Screen {
    fn on(self) -> bool {
        self.guest_on() && !self.host_off
    }

    /// What mothershipd hears: without its own order. That one follows from the guest's state and can come late, when the
    /// guest shows again already; told back as the guest's, it would never be taken back.
    fn guest_on(self) -> bool {
        !self.off && !self.blanked
    }
}

/// Is the guest's screen off by its last word (GUEST_POWER's text)?
fn guest_off(said: Option<&str>) -> bool {
    said.is_some_and(|s| s.trim() == "off")
}

/// The display goes off with `flipping` on its way in place of `shown`: the one to show when it comes on again (the
/// newest), and the one to give back.
fn kept(shown: Scan, flipping: Scan) -> (Scan, Scan) {
    match flipping {
        Scan::None => (shown, Scan::None),
        f => (f, shown),
    }
}

/// When frames that aren't shown are done: one per refresh of the panel.
struct Pace {
    period: Duration,
    last: Option<Instant>,
    /// a timer is set for the next
    waiting: bool,
}

impl Pace {
    fn new(hz: u32) -> Self {
        Self { period: Duration::from_secs(1) / hz.max(1), last: None, waiting: false }
    }

    /// A frame came: how long until it is done (None: now, the last one was a refresh ago or more).
    fn next(&mut self, now: Instant) -> Option<Duration> {
        let wait = self.last.map_or(Duration::ZERO, |l| (l + self.period).saturating_duration_since(now));
        if wait.is_zero() {
            self.sent(now);
            return None;
        }
        Some(wait)
    }

    /// One is done, on the grid of the one before: a late timer doesn't slow the rate.
    fn sent(&mut self, now: Instant) {
        self.last = Some(match self.last.map(|l| l + self.period) {
            Some(due) if due <= now && now - due < self.period => due,
            _ => now,
        });
    }
}

/// A frame waiting for the flip in progress (the newest wins).
enum Queued {
    Client(WlBuffer),
    Copy(usize),
}

#[derive(Default)]
struct ClientState {
    compositor: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

pub struct State {
    dh: DisplayHandle,
    lh: LoopHandle<'static, State>,
    stop: LoopSignal,
    /// the display shown on now (empty: none)
    pub output: String,
    vm_dir: Option<PathBuf>,
    last_target_check: Instant,
    want_mode: Option<(u16, u16)>,
    compositor: CompositorState,
    xdg: XdgShellState,
    shm: ShmState,
    dmabuf: DmabufState,
    _dmabuf_global: DmabufGlobal,
    seat_state: SeatState<State>,
    _seat: Seat<State>,
    renderer: GlesRenderer,
    /// for copies: the allocator and its buffers (at the leased mode's size; none while nothing is copied)
    copier: (GbmAllocator<OwnedFd>, Vec<CopySlot>),
    copying: Copying,
    /// a frame couldn't be shown and the guest was told it is done: it may draw into the buffer still on screen
    unshown: bool,
    /// frames refused by the display in a row, and why
    refused: (u32, String),
    /// a frame of the guest was on the display since the lease began
    seen: bool,
    /// what display.state says
    told: Option<Now>,
    /// stats: the buffer on screen was already counted as drawn into
    overdrawn: bool,
    pub lease: lease::Lease,
    pub kms: Option<Kms>,
    kms_token: Option<RegistrationToken>,
    shown: Scan,
    flipping: Scan,
    queued: Option<Queued>,
    /// the newest guest frame that arrived before the lease (the lease follows the guest's first frame, so a boot
    /// splash drawn once would otherwise never be shown): presented when the lease is granted
    early: Option<WlBuffer>,
    /// surfaces waiting for a frame callback
    pending_frame: Vec<WlSurface>,
    pace: Pace,
    pub toplevel: Option<ToplevelSurface>,
    /// the guest's screen is off
    pub panel_off: bool,
    /// why it is off
    screen: Screen,
    /// the guest's display state, to mothershipd (a thread sends it, in order)
    teller: Option<Sender<bool>>,
    report: report::Report,
    start: Instant,
}

/// What display.state is made of.
#[derive(Debug, Clone, PartialEq)]
struct Now {
    output: String,
    lease: bool,
    window: bool,
    seen: bool,
    off: bool,
    copying: bool,
    refused: Option<String>,
}

impl Now {
    fn report(&self) -> Report {
        let off = "the VM's screen is off";
        let (state, why) = if !self.lease {
            (Progress::Lent, "the display hasn't changed over to the VM".to_string())
        } else if let Some(e) = &self.refused {
            (Progress::Lent, format!("the display refuses the VM's frames: {e}"))
        } else if self.seen {
            (Progress::Working, if self.off { off } else if self.copying { "its frames are copied: it draws into the picture on screen" } else { "" }.into())
        } else if self.off {
            (Progress::Ready, off.into())
        } else if self.window {
            (Progress::Ready, String::new())
        } else {
            (Progress::Lent, "the VM hasn't switched its display on yet".into())
        };
        Report::new(state, why)
    }
}

impl State {
    fn write_state(&mut self) {
        let Some(d) = &self.vm_dir else { return };
        let now = Now {
            output: self.output.clone(),
            lease: self.kms.is_some(),
            window: self.toplevel.is_some(),
            seen: self.seen,
            off: self.panel_off,
            copying: matches!(self.copying, Copying::Auto(_)) && self.copying.on(),
            refused: (self.refused.0 >= 3).then(|| self.refused.1.clone()),
        };
        if self.told.as_ref() == Some(&now) {
            return;
        }
        let group = if now.output.is_empty() || now.output == mship_core::device::panel_output() { "display" } else { "display-ext" };
        if let Err(e) = Seen::new([(group.to_string(), now.report())].into()).save(&d.join(DISPLAY_STATE)) {
            self.report.warn_once(&format!("{DISPLAY_STATE}: {e}"));
        }
        self.told = Some(now);
    }

    /// The copies' buffers go once none is on its way to the display.
    fn free_copies(&mut self) {
        let used = matches!(self.shown, Scan::Copy(_)) || matches!(self.flipping, Scan::Copy(_)) || matches!(self.queued, Some(Queued::Copy(_)));
        if self.copying.on() || used {
            return;
        }
        for s in self.copier.1.drain(..) {
            if let (Some(k), Some(fb)) = (&self.kms, s.fb) {
                k.rm_fb(fb);
            }
        }
    }

    fn send_frame_done(&mut self) {
        let t = self.start.elapsed().as_millis() as u32;
        for s in self.pending_frame.drain(..) {
            with_states(&s, |states| {
                for cb in states.cached_state.get::<SurfaceAttributes>().current().frame_callbacks.drain(..) {
                    cb.done(t);
                }
            });
        }
    }

    fn release(&mut self, s: Scan) {
        match s {
            Scan::Client(b, fb) => {
                if let Some(k) = &self.kms {
                    k.rm_fb(fb);
                }
                b.release();
            }
            Scan::None | Scan::Dumb(_) | Scan::Copy(_) => {}
        }
    }

    fn drop_queued(&mut self) {
        if let Some(Queued::Client(b)) = self.queued.take() {
            b.release();
        }
    }

    /// Stats: count the buffer on screen once if the GPU is drawing into it.
    fn check_overdrawn(&mut self) {
        if self.report.stats.on
            && !self.overdrawn
            && let Scan::Client(b, _) = &self.shown
            && being_drawn(b)
        {
            self.overdrawn = true;
            self.report.stats.overdrawn += 1;
        }
    }

    /// A page flip finished: the previous frame is off screen.
    fn on_flip(&mut self) {
        if let Some(k) = self.kms.as_mut() {
            k.flip_pending = false;
        }
        // the buffer that was on screen until now: the guest hears of this flip only below, so a pending write means
        // that it doesn't wait for its flips
        self.check_overdrawn();
        if let Scan::Client(b, _) = &self.shown
            && !std::mem::take(&mut self.unshown)
            && self.copying.watches()
            && being_drawn(b)
            && let Some(d) = self.copying.hit(Instant::now())
        {
            log(format!("the guest draws into the buffer on screen (its flips don't wait for the display): copying its frames for {} s", d.as_secs()));
        }
        self.overdrawn = false;
        self.seen = true;
        let old = std::mem::replace(&mut self.shown, std::mem::replace(&mut self.flipping, Scan::None));
        self.release(old);
        self.free_copies();
        self.report.stats.flip();
        // Frame callbacks say "your frame is on screen": crosvm completes the guest's flush fence on them, and the
        // guest then draws into the buffer it showed before. A frame queued behind this flip isn't on screen yet:
        // its callbacks wait for its own flip (sent now only if nothing more is flipping).
        match self.queued.take() {
            Some(Queued::Client(b)) => self.present_client(b),
            Some(Queued::Copy(i)) => self.present_copy(i),
            None => {}
        }
        if !self.flipping() {
            // the display paced it
            self.pace.last = Some(Instant::now());
            self.send_frame_done();
        }
    }

    fn flipping(&self) -> bool {
        self.kms.as_ref().is_some_and(|k| k.flip_pending)
    }

    /// Frame callbacks of frames that won't flip (nothing pending: panel off, no lease, a failed commit): the guest is
    /// never left waiting for a frame that is not coming. They complete at the display's rate, as if it were shown: at
    /// once, a VM in the background would draw as fast as its GPU can.
    fn frame_done_unless_flipping(&mut self) {
        if self.flipping() || self.pace.waiting {
            return;
        }
        match self.pace.next(Instant::now()) {
            None => self.send_frame_done(),
            Some(wait) => {
                self.pace.waiting = true;
                let timer = self.lh.insert_source(Timer::from_duration(wait), |_, _, st: &mut State| {
                    st.pace.waiting = false;
                    // (a flip that began meanwhile completes them)
                    if !st.flipping() {
                        st.pace.sent(Instant::now());
                        st.send_frame_done();
                    }
                    TimeoutAction::Drop
                });
                if timer.is_err() {
                    self.pace.waiting = false;
                    self.send_frame_done();
                }
            }
        }
    }

    fn commit(&mut self, fb: framebuffer::Handle, w: u32, h: u32) -> bool {
        if self.panel_off {
            return false;
        }
        let Some(k) = self.kms.as_mut() else { return false };
        match k.commit(fb, w, h) {
            Commit::Ok => {
                self.refused.0 = 0;
                true
            }
            Commit::Failed(e) => {
                self.refused = (self.refused.0 + 1, e);
                self.unshown = true;
                false
            }
            Commit::Drop => {
                // the display came back after an unplug: give the lease back, once this frame is done with its buffers
                self.lh.insert_idle(|st| {
                    if st.lease.lease.is_some() {
                        log("lease dropped: commits keep failing");
                        st.lease_finished();
                    }
                });
                false
            }
        }
    }

    /// The guest's newest frame, for when the display is there and on (the one before it goes back).
    fn keep(&mut self, b: WlBuffer) {
        if let Some(old) = self.early.replace(b) {
            old.release();
        }
    }

    /// Show a guest frame: its copy in copy mode, else (or without a free slot) its own buffer.
    fn present_client(&mut self, b: WlBuffer) {
        if self.panel_off {
            return self.keep(b);
        }
        if self.copying.over(Instant::now()) {
            log("zero copy again");
        }
        if self.copying.on()
            && let Some(i) = self.copy_frame(&b)
        {
            b.release();
            return self.present_copy(i);
        }
        self.present_buffer(b)
    }

    /// Show one client buffer (it is released once off screen, or now if it cannot be shown).
    fn present_buffer(&mut self, b: WlBuffer) {
        let Some(k) = self.kms.as_ref() else { return b.release() };
        if self.panel_off {
            return b.release();
        }
        if k.flip_pending {
            if self.queued.is_some() {
                self.report.stats.dropped += 1;
            }
            self.drop_queued();
            self.queued = Some(Queued::Client(b));
            return;
        }
        if let Ok(d) = get_dmabuf(&b) {
            // zero copy: scan the guest's buffer out directly
            let planes = planes_of(d);
            let (w, h) = planes.size;
            self.report.log_path(&format!("frames: dmabuf {w}x{h} format {:?} modifier {:#x} (zero copy)", d.format().code, planes.modifier));
            match k.add_fb(&planes) {
                Ok(fb) => {
                    if self.report.stats.on && being_drawn(&b) {
                        self.report.stats.unfinished += 1;
                    }
                    if self.commit(fb, w, h) {
                        self.flipping = Scan::Client(b, fb);
                    } else {
                        if let Some(k) = &self.kms {
                            k.rm_fb(fb);
                        }
                        b.release();
                    }
                }
                Err(e) => {
                    self.report.warn_once(&format!("kms: dmabuf not scanout-capable ({e})"));
                    self.refused = (self.refused.0 + 1, e.to_string());
                    self.unshown = true;
                    b.release();
                }
            }
            return;
        }
        // shm: one copy into a dumb buffer
        let k = self.kms.as_mut().unwrap();
        let fb = with_buffer_contents(&b, |ptr, len, d| {
            let data = unsafe { std::slice::from_raw_parts(ptr.add(d.offset as usize), len - d.offset as usize) };
            k.copy(data, d.width as u32, d.height as u32, d.stride as usize)
        })
        .ok()
        .flatten();
        b.release();
        self.report.log_path("frames: shm (one copy)");
        if let Some(fb) = fb {
            let (w, h) = self.kms.as_ref().unwrap().size();
            if self.commit(fb, w, h) {
                self.flipping = Scan::Dumb(fb);
            }
        }
    }

    fn present_copy(&mut self, i: usize) {
        let Some(k) = self.kms.as_ref() else { return };
        if self.panel_off {
            return;
        }
        if k.flip_pending {
            if self.queued.is_some() {
                self.report.stats.dropped += 1;
            }
            self.drop_queued();
            self.queued = Some(Queued::Copy(i));
            return;
        }
        let (w, h) = k.size();
        let slots = &mut self.copier.1;
        if slots[i].fb.is_none() {
            slots[i].fb = k.add_fb(&planes_of(&slots[i].dmabuf)).map_err(|e| log(format!("copy: addfb: {e}"))).ok();
        }
        if let Some(fb) = slots[i].fb
            && self.commit(fb, w, h)
        {
            self.flipping = Scan::Copy(i);
        }
    }

    /// copy mode: the guest frame drawn by the GPU into one of our scanout buffers (taken now: the guest may reuse
    /// its buffer right away); None if no buffer is free or the copy failed
    fn copy_frame(&mut self, b: &WlBuffer) -> Option<usize> {
        let (w, h) = self.kms.as_ref()?.size();
        let (alloc, slots) = &mut self.copier;
        if slots.first().is_some_and(|s| s.dmabuf.size() != Size::from((w as i32, h as i32))) {
            slots.clear();
        }
        if slots.is_empty() {
            for _ in 0..COPIES {
                // the display reads linear XRGB at any size
                let bo = alloc.create_buffer_with_flags(w, h, Fourcc::Xrgb8888, &[Modifier::Linear], GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT).ok()?;
                let dmabuf = bo.export().ok()?;
                slots.push(CopySlot { _bo: bo, dmabuf, fb: None });
            }
            log(format!("copy: guest frames are copied into own {w}x{h} scanout buffers"));
        }
        // shown, flipping or queued: busy
        let mut used = vec![];
        for s in [&self.shown, &self.flipping] {
            if let Scan::Copy(j) = s {
                used.push(*j);
            }
        }
        let queued = match &self.queued {
            Some(Queued::Copy(j)) => Some(*j),
            _ => None,
        };
        // a free slot, else the queued copy's (not on screen yet: this newer frame replaces it)
        let i = match (0..slots.len()).find(|i| !used.contains(i) && Some(*i) != queued) {
            Some(i) => i,
            None => match queued {
                Some(j) => {
                    self.queued = None;
                    self.report.stats.dropped += 1;
                    j
                }
                None => {
                    self.report.stats.no_slot += 1;
                    return None;
                }
            },
        };
        let t0 = Instant::now();
        // the guest frame as a texture; crosvm passes native-context buffers without a modifier, and EGL won't
        // import those: they are linear (the guest KMS only offers linear)
        let tex = match get_dmabuf(b) {
            Ok(d) if matches!(d.format().modifier, Modifier::Invalid | Modifier::Linear) => import_linear(&mut self.renderer, d),
            Ok(d) => self.renderer.import_dmabuf(d, None),
            Err(_) => self.renderer.import_shm_buffer(b, None, &[]),
        }
        .map_err(|e| log(format!("copy: import: {e}")))
        .ok()?;
        let mut target = slots[i].dmabuf.clone();
        let size = Size::from((w as i32, h as i32));
        let mut fb = self.renderer.bind(&mut target).ok()?;
        let tex_size = smithay::backend::renderer::Texture::size(&tex);
        let sync = (|| {
            let mut frame = self.renderer.render(&mut fb, size, Transform::Normal)?;
            smithay::backend::renderer::Frame::render_texture_from_to(
                &mut frame, &tex, Rectangle::from_size(tex_size.to_f64()), Rectangle::from_size(size), &[Rectangle::from_size(size)],
                // all opaque: a console's black has alpha 0, and blended it leaves the slot's last frame showing
                &[Rectangle::from_size(size)],
                Transform::Normal, 1.0,
            )?;
            frame.finish()
        })()
        .map_err(|e| log(format!("copy: render: {e}")))
        .ok()?;
        let _ = sync.wait();
        let us = t0.elapsed().as_micros() as u64;
        self.report.stats.copies += 1;
        self.report.stats.copy_us += us;
        self.report.stats.copy_max_us = self.report.stats.copy_max_us.max(us);
        Some(i)
    }

    /// The VM committed a surface.
    fn on_commit(&mut self, s: &WlSurface) {
        if let Some(tl) = self.toplevel.as_ref().filter(|t| t.wl_surface() == s && !t.is_initial_configure_sent()) {
            // the VM's toplevel: fullscreen at the leased mode's size (no client-side title bar or shadow)
            let size = self.kms.as_ref().map(|k| k.size())
                .or_else(|| mship_core::device::panel().map(|p| (p.width, p.height))).unwrap_or((1080, 1920));
            configure(tl, size);
        }
        let buffer = with_states(s, |states| match states.cached_state.get::<SurfaceAttributes>().current().buffer.take() {
            Some(BufferAssignment::NewBuffer(b)) => Some(b),
            _ => None,
        });
        if self.pending_frame.len() < 8 {
            self.pending_frame.push(s.clone());
        }
        self.report.stats.commits += 1;
        // the VM's frame (not a cursor or popup): about the leased mode's size
        let big = |b: &WlBuffer| {
            let (bw, bh) = buffer_size(b);
            self.kms.as_ref().is_some_and(|k| {
                let (w, h) = k.size();
                bw >= w * 3 / 4 && bh >= h * 3 / 4
            })
        };
        if let Some(b) = &buffer {
            let (bw, bh) = buffer_size(b);
            let kind = if get_dmabuf(b).is_ok() { "dmabuf" } else { "shm" };
            let shown = if self.kms.is_none() { "not shown: no lease" } else if big(b) { "shown" } else { "not shown: smaller than the display" };
            self.report.log_frame_kind(format!("{kind} {bw}x{bh}, {shown}"));
        }
        match buffer {
            Some(b) if big(&b) => {
                self.present_client(b); // frame callbacks complete on page flip
                self.frame_done_unless_flipping();
            }
            Some(b) if self.kms.is_none() => {
                self.keep(b);
                self.frame_done_unless_flipping();
            }
            other => {
                if let Some(b) = other {
                    b.release();
                }
                self.frame_done_unless_flipping(); // not on screen: let the guest keep rendering
            }
        }
    }

    /// A lease fd from sway: KMS on it, the newest frame on screen.
    pub fn lease_granted(&mut self, fd: OwnedFd) {
        log(format!("lease granted (fd {})", fd.as_raw_fd()));
        match Kms::open(fd, self.want_mode) {
            Ok(k) => {
                let src = Generic::new(k.card.0.try_clone().expect("dup lease fd"), Interest::READ, Mode::Level);
                self.kms_token = self
                    .lh
                    .insert_source(src, |_, _, st: &mut State| {
                        let n = st.kms.as_ref().map_or(0, |k| k.flips());
                        for _ in 0..n.min(1) {
                            st.on_flip();
                        }
                        Ok(PostAction::Continue)
                    })
                    .ok();
                self.kms = Some(k);
                if self.panel_off {
                    self.kms.as_mut().unwrap().power_off();
                } else if let Some(b) = self.early.take() {
                    // the frame drawn before the lease (a boot splash): on screen now
                    self.present_client(b);
                }
                if let (Some(tl), Some(k)) = (&self.toplevel, &self.kms) {
                    configure(tl, k.size()); // the VM's window follows the leased display's mode
                }
            }
            Err(e) => {
                log(e);
                self.lease.destroy();
            }
        }
    }

    /// The display the VM's handles name, if sway offers it (or we hold it already); the lease moves there.
    pub fn retarget(&mut self) {
        self.last_target_check = Instant::now();
        let want = match &self.vm_dir {
            Some(d) => mship_core::device::vm_output(d),
            None => Some(std::env::var("MSHIP_VM_OUTPUT").ok().filter(|o| !o.is_empty()).unwrap_or_else(mship_core::device::panel_output)),
        };
        let held = self.lease.lease.is_some() && !self.output.is_empty();
        let want = want.filter(|w| (held && *w == self.output) || self.lease.offers.iter().any(|(n, _)| n == w));
        let cur = (!self.output.is_empty()).then(|| self.output.clone());
        if want == cur {
            if want.is_some() && self.lease.connector.is_none() {
                self.lease.connector = self.lease.offers.iter().find(|(n, _)| *n == self.output).map(|(_, c)| c.clone());
            }
            lease::try_lease(self);
            return;
        }
        if self.lease.lease.is_some() {
            log(format!("leaving {}", self.output));
            self.kms_close();
            self.lease.destroy();
        }
        self.lease.connector = None;
        match want {
            Some(w) => {
                log(format!("showing on {w}"));
                self.lease.connector = self.lease.offers.iter().find(|(n, _)| *n == w).map(|(_, c)| c.clone());
                self.output = w;
                lease::try_lease(self);
            }
            None => self.output.clear(),
        }
    }

    pub fn lease_finished(&mut self) {
        log(format!("lease finished: {} back with sway", self.output));
        self.kms_close();
        self.lease.destroy();
    }

    pub fn kms_close(&mut self) {
        if let Some(t) = self.kms_token.take() {
            self.lh.remove(t);
        }
        let shown = std::mem::replace(&mut self.shown, Scan::None);
        let flipping = std::mem::replace(&mut self.flipping, Scan::None);
        self.release(shown);
        self.release(flipping);
        self.drop_queued();
        for s in &mut self.copier.1 {
            s.fb = None;
        }
        (self.seen, self.unshown, self.refused.0) = (false, false, 0);
        if let Some(k) = self.kms.take() {
            k.close();
        }
        self.send_frame_done();
    }

    /// mothershipd builds the power vote of a VM without a guest adapter from its display state.
    fn tell_display(&self, on: bool) {
        if let Some(t) = &self.teller {
            let _ = t.send(on);
        }
    }

    /// The guest said or did something about its screen.
    fn screen(&mut self, now: Screen) {
        self.screen = now;
        self.power(!now.on());
        self.tell_display(now.guest_on());
    }

    /// The guest's display power: CRTC off (panel + backlight off) / back on with the current frame.
    fn power(&mut self, off: bool) {
        if off == self.panel_off {
            return;
        }
        log(format!("guest display {}", if off { "off: panel off" } else { "on: panel on" }));
        if off {
            if let Some(k) = self.kms.as_mut() {
                k.power_off();
            }
            self.panel_off = true;
            // the newest frame is the one that comes with "on", also if it isn't on the display yet
            let (shown, flipping) = (std::mem::replace(&mut self.shown, Scan::None), std::mem::replace(&mut self.flipping, Scan::None));
            let (mut keep, back) = kept(shown, flipping);
            self.release(back);
            match self.queued.take() {
                Some(Queued::Client(b)) => self.keep(b),
                Some(Queued::Copy(i)) => {
                    let (newest, back) = kept(keep, Scan::Copy(i));
                    self.release(back);
                    keep = newest;
                }
                None => {}
            }
            self.shown = keep;
            self.send_frame_done();
            return;
        }
        self.panel_off = false;
        if self.kms.is_none() {
            return;
        }
        // the newest frame at once: a guest that only stopped blanking (no damage) may not send another
        if let Some(b) = self.early.take() {
            return self.present_client(b);
        }
        match std::mem::replace(&mut self.shown, Scan::None) {
            Scan::Client(b, fb) => {
                let (w, h) = buffer_size(&b);
                if self.commit(fb, w, h) {
                    self.flipping = Scan::Client(b, fb);
                } else {
                    self.release(Scan::Client(b, fb));
                }
            }
            Scan::Copy(i) => self.present_copy(i),
            Scan::Dumb(fb) => {
                let (w, h) = self.kms.as_ref().unwrap().size();
                if self.commit(fb, w, h) {
                    self.flipping = Scan::Dumb(fb);
                }
            }
            Scan::None => {}
        }
    }
}

/// The thread that tells mothershipd: one, so that the last thing told is the last that happened.
fn teller(vm: String) -> Sender<bool> {
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    std::thread::spawn(move || {
        while let Ok(on) = rx.recv() {
            let on = rx.try_iter().last().unwrap_or(on);
            if let Err(e) = mship_core::client::call(mship_core::api::Op::VmDisplay { vm: vm.clone(), on }) {
                log(format!("mothershipd: vm.display: {e}"));
            }
        }
    });
    tx
}

fn configure(tl: &ToplevelSurface, (w, h): (u32, u32)) {
    tl.with_pending_state(|s| {
        s.size = Some((w as i32, h as i32).into());
        s.states.set(xdg_toplevel::State::Fullscreen);
        s.states.set(xdg_toplevel::State::Activated);
    });
    tl.send_configure();
}

/// Is a GPU write to this buffer pending? (its dma-buf's write fence: the host's msm driver attaches one for every
/// submit of the guest's context that names the buffer)
fn being_drawn(b: &WlBuffer) -> bool {
    get_dmabuf(b).is_ok_and(|d| {
        d.handles().any(|fd| {
            let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            unsafe { libc::poll(&mut p, 1, 0) == 0 }
        })
    })
}

fn buffer_size(b: &WlBuffer) -> (u32, u32) {
    if let Ok(d) = get_dmabuf(b) {
        return (d.width(), d.height());
    }
    with_buffer_contents(b, |_, _, d| (d.width as u32, d.height as u32)).unwrap_or((0, 0))
}

fn planes_of(d: &Dmabuf) -> Planes {
    Planes {
        size: (d.width(), d.height()),
        format: d.format().code as u32,
        modifier: u64::from(d.format().modifier),
        fds: d
            .handles()
            .zip(d.offsets())
            .zip(d.strides())
            .filter_map(|((fd, o), s)| Some((fd.try_clone_to_owned().ok()?, o, s)))
            .collect(),
    }
}

// ------------------------------------------------------------------ the compositor crosvm sees
impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.on_commit(surface);
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let title = with_states(surface.wl_surface(), |s| {
            s.data_map.get::<XdgToplevelSurfaceData>().and_then(|d| d.lock().unwrap().title.clone())
        });
        log(format!("crosvm window: {}", title.as_deref().unwrap_or("(untitled)"))); // the launcher waits for this line
        self.toplevel = Some(surface);
        self.screen(Screen { blanked: false, host_off: false, ..self.screen });
    }

    /// crosvm closes its window when the guest disables its scanout (it blanked its screen): the output goes off
    /// until the guest shows a frame again (a new window).
    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if self.toplevel.as_ref() == Some(&surface) {
            if let Some(b) = self.early.take() {
                b.release();
            }
            self.toplevel = None;
            self.screen(Screen { blanked: true, ..self.screen });
        }
    }

    fn new_popup(&mut self, _: PopupSurface, _: PositionerState) {}

    fn grab(&mut self, _: PopupSurface, _: WlSeat, _: Serial) {}

    fn reposition_request(&mut self, _: PopupSurface, _: PositionerState, _: u32) {}
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }

    fn dmabuf_imported(&mut self, _: &DmabufGlobal, _: Dmabuf, notifier: ImportNotifier) {
        let _ = notifier.successful::<State>();
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<State> {
        &mut self.seat_state
    }
}

delegate_compositor!(State);
delegate_xdg_shell!(State);
delegate_shm!(State);
delegate_dmabuf!(State);
delegate_seat!(State);

fn render_node() -> Option<PathBuf> {
    let mut n: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|f| f.to_string_lossy().starts_with("renderD")))
        .collect();
    n.sort();
    n.into_iter().next()
}

/// The signals run() reads. It blocks them in the calling thread and in those started after it, so it comes before any
/// thread: in one that doesn't block them (the teller, Mesa's), SIGUSR1 or SIGUSR2 ends the presenter.
fn signals() -> Result<Signals, String> {
    Signals::new(&[Signal::SIGHUP, Signal::SIGUSR1, Signal::SIGUSR2, Signal::SIGTERM, Signal::SIGINT]).map_err(|e| e.to_string())
}

fn run(sock: PathBuf) -> Result<(), String> {
    let signals = signals()?;
    let want_mode = std::env::var("MSHIP_VM_MODE").ok().and_then(|m| {
        let (w, h) = m.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    });
    let present = std::env::var("MSHIP_VM_PRESENT").unwrap_or_default();

    let mut ev: EventLoop<'static, State> = EventLoop::try_new().map_err(|e| e.to_string())?;
    let display: Display<State> = Display::new().map_err(|e| e.to_string())?;
    let dh = display.handle();

    // the GPU (render node): linux-dmabuf formats, and the copies
    let node = render_node().ok_or("no render node")?;
    let gpu: OwnedFd = std::fs::OpenOptions::new().read(true).write(true).open(&node).map_err(|e| format!("{}: {e}", node.display()))?.into();
    let gbm = |fd: &OwnedFd| -> Result<GbmDevice<OwnedFd>, String> {
        GbmDevice::new(fd.try_clone().map_err(|e| e.to_string())?).map_err(|e| format!("gbm: {e}"))
    };
    let egl = unsafe { EGLDisplay::new(gbm(&gpu)?) }.map_err(|e| format!("egl: {e}"))?;
    let renderer = unsafe { GlesRenderer::new(EGLContext::new(&egl).map_err(|e| format!("egl context: {e}"))?) }.map_err(|e| format!("gles: {e}"))?;
    let alloc = GbmAllocator::new(gbm(&gpu)?, GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
    let copying = match present.as_str() {
        "copy" => Copying::Always,
        "zerocopy" => Copying::Never,
        _ => Copying::Auto(Auto::default()),
    };

    let mut dmabuf = DmabufState::new();
    let dmabuf_global = dmabuf.create_global::<State>(&dh, renderer.dmabuf_formats());
    let mut seat_state = SeatState::new();
    let seat = seat_state.new_wl_seat(&dh, "seat0");

    // sway: its drm lease device
    let (lease, queue) = lease::connect().map_err(|e| format!("cannot connect to sway: {e}"))?;
    let mut st = State {
        dh: dh.clone(),
        lh: ev.handle(),
        stop: ev.get_signal(),
        output: String::new(),
        vm_dir: std::env::var_os("MSHIP_VM_DIR").map(PathBuf::from),
        last_target_check: Instant::now(),
        want_mode,
        compositor: CompositorState::new::<State>(&dh),
        xdg: XdgShellState::new::<State>(&dh),
        shm: ShmState::new::<State>(&dh, vec![]),
        dmabuf,
        _dmabuf_global: dmabuf_global,
        seat_state,
        _seat: seat,
        renderer,
        copier: (alloc, vec![]),
        copying,
        unshown: false,
        refused: (0, String::new()),
        seen: false,
        told: None,
        overdrawn: false,
        lease,
        kms: None,
        kms_token: None,
        shown: Scan::None,
        flipping: Scan::None,
        queued: None,
        early: None,
        pending_frame: vec![],
        pace: Pace::new(mship_core::device::panel().map_or(60, |p| p.refresh_hz)),
        toplevel: None,
        panel_off: false,
        screen: Screen::default(),
        teller: std::env::var_os("MSHIP_VM_DIR").and_then(|d| PathBuf::from(d).file_name().map(|n| teller(n.to_string_lossy().into_owned()))),
        report: report::Report::new(std::env::var_os("MSHIP_VM_DISPLAY_STATS").is_some()),
        start: Instant::now(),
    };
    lease::start(&mut st, queue)?;

    // crosvm's socket
    let _ = std::fs::remove_file(&sock);
    let listener = ListeningSocket::bind_absolute(sock.clone()).map_err(|e| format!("cannot listen on {}: {e}", sock.display()))?;
    ev.handle()
        .insert_source(Generic::new(listener, Interest::READ, Mode::Level), |_, l, st: &mut State| {
            while let Ok(Some(stream)) = l.accept() {
                let _ = st.dh.insert_client(stream, Arc::new(ClientState::default()));
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.to_string())?;
    ev.handle()
        .insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, d, st: &mut State| {
            unsafe {
                let _ = d.get_mut().dispatch_clients(st);
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.to_string())?;
    if st.report.stats.on {
        // a write to the buffer on screen can start and end between two flips
        ev.handle()
            .insert_source(Timer::immediate(), |_, _, st: &mut State| {
                st.check_overdrawn();
                TimeoutAction::ToDuration(Duration::from_millis(1))
            })
            .map_err(|e| e.to_string())?;
    }
    ev.handle()
        .insert_source(signals, |e, _, st: &mut State| {
            match e.signal() {
                // the guest's own display power (Android's power mode): mothershipd hears of it too, as of a blank
                // (its power vote, the VM pool's share)
                Signal::SIGHUP => {
                    let said = st.vm_dir.as_ref().and_then(|d| std::fs::read_to_string(d.join(GUEST_POWER)).ok());
                    st.screen(Screen { off: guest_off(said.as_deref()), ..st.screen });
                }
                s @ (Signal::SIGUSR1 | Signal::SIGUSR2) => st.screen(Screen { host_off: s == Signal::SIGUSR1, ..st.screen }),
                _ => st.stop.stop(),
            }
        })
        .map_err(|e| e.to_string())?;
    log(format!("presenting through a DRM lease on the display the VM's handles name; crosvm socket {}", sock.display()));
    ev.run(Some(Duration::from_secs(1)), &mut st, |st| {
        let _ = st.dh.flush_clients();
        // the VM's display handles (given/taken) and a monitor plugged or unplugged: at most twice a second
        if st.last_target_check.elapsed() >= Duration::from_millis(500) {
            st.retarget();
        }
        st.lease.flush();
        st.write_state();
        if st.lease.lost {
            log("sway connection lost");
            st.stop.stop();
        }
    })
    .map_err(|e| e.to_string())?;
    st.kms_close();
    let _ = std::fs::remove_file(&sock);
    Ok(())
}

fn main() -> std::process::ExitCode {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 2 {
        eprintln!("usage: mship-presenter <socket path>");
        return std::process::ExitCode::from(2);
    }
    match run(PathBuf::from(&a[1])) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            log(e);
            std::process::ExitCode::FAILURE
        }
    }
}

/// A linear dmabuf as a texture, with the modifier stated: smithay leaves LINEAR out of the EGL attributes (it is
/// "no modifier" to it), and Mesa then cannot import the guest's buffers.
fn import_linear(renderer: &mut GlesRenderer, d: &Dmabuf) -> Result<GlesTexture, GlesError> {
    use smithay::backend::egl::ffi::egl;
    use smithay::backend::renderer::gles::ffi;
    const PLANES: [[u32; 5]; 4] = [
        [egl::DMA_BUF_PLANE0_FD_EXT, egl::DMA_BUF_PLANE0_OFFSET_EXT, egl::DMA_BUF_PLANE0_PITCH_EXT, egl::DMA_BUF_PLANE0_MODIFIER_LO_EXT, egl::DMA_BUF_PLANE0_MODIFIER_HI_EXT],
        [egl::DMA_BUF_PLANE1_FD_EXT, egl::DMA_BUF_PLANE1_OFFSET_EXT, egl::DMA_BUF_PLANE1_PITCH_EXT, egl::DMA_BUF_PLANE1_MODIFIER_LO_EXT, egl::DMA_BUF_PLANE1_MODIFIER_HI_EXT],
        [egl::DMA_BUF_PLANE2_FD_EXT, egl::DMA_BUF_PLANE2_OFFSET_EXT, egl::DMA_BUF_PLANE2_PITCH_EXT, egl::DMA_BUF_PLANE2_MODIFIER_LO_EXT, egl::DMA_BUF_PLANE2_MODIFIER_HI_EXT],
        [egl::DMA_BUF_PLANE3_FD_EXT, egl::DMA_BUF_PLANE3_OFFSET_EXT, egl::DMA_BUF_PLANE3_PITCH_EXT, egl::DMA_BUF_PLANE3_MODIFIER_LO_EXT, egl::DMA_BUF_PLANE3_MODIFIER_HI_EXT],
    ];
    let mut attrs = vec![egl::WIDTH as i32, d.width() as i32, egl::HEIGHT as i32, d.height() as i32, egl::LINUX_DRM_FOURCC_EXT as i32, d.format().code as i32];
    for (n, ((fd, off), stride)) in PLANES.iter().zip(d.handles().zip(d.offsets()).zip(d.strides())) {
        // DRM_FORMAT_MOD_LINEAR = 0 (both halves)
        attrs.extend([n[0] as i32, fd.as_raw_fd(), n[1] as i32, off as i32, n[2] as i32, stride as i32, n[3] as i32, 0, n[4] as i32, 0]);
    }
    attrs.push(egl::NONE as i32);
    let dpy = renderer.egl_context().display().get_display_handle();
    let image = unsafe { egl::CreateImageKHR(**dpy, egl::NO_CONTEXT, egl::LINUX_DMA_BUF_EXT, std::ptr::null(), attrs.as_ptr()) };
    if image == egl::NO_IMAGE_KHR {
        return Err(GlesError::BindBufferEGLError(smithay::backend::egl::Error::EGLImageCreationFailed));
    }
    let tex = renderer.with_context(|gl| unsafe {
        let mut tex = 0;
        gl.GenTextures(1, &mut tex);
        gl.BindTexture(ffi::TEXTURE_2D, tex);
        gl.EGLImageTargetTexture2DOES(ffi::TEXTURE_2D, image);
        gl.BindTexture(ffi::TEXTURE_2D, 0);
        tex
    });
    // the texture keeps the buffer
    unsafe { egl::DestroyImageKHR(**dpy, image) };
    Ok(unsafe { GlesTexture::from_raw(renderer, Some(ffi::RGBA8), true, tex?, d.size()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_doesnt_light_a_screen_that_is_off() {
        let s = Screen { off: true, host_off: false, blanked: true };
        assert!(!Screen { blanked: false, ..s }.on());
        let late = Screen { off: false, blanked: false, host_off: true };
        assert!(!late.on() && late.guest_on(), "mothershipd's order isn't the guest's state");
        assert!(!Screen { off: false, ..s }.on());
        assert!(Screen::default().on());
        assert!(guest_off(Some("off")) && !guest_off(Some("on")) && !guest_off(None));
    }

    #[test]
    fn the_newest_frame_is_kept_while_the_display_is_off() {
        assert!(matches!(kept(Scan::Copy(0), Scan::Copy(1)), (Scan::Copy(1), Scan::Copy(0))));
        assert!(matches!(kept(Scan::Copy(0), Scan::None), (Scan::Copy(0), Scan::None)));
        assert!(matches!(kept(Scan::None, Scan::Copy(1)), (Scan::Copy(1), Scan::None)));
    }

    #[test]
    fn frames_nobody_sees_are_done_at_the_panels_rate() {
        let t0 = Instant::now();
        let mut p = Pace::new(60);
        let (mut now, mut done) = (t0, 0);
        // a guest that draws again 200 us after each frame is done, timers up to 1 ms late
        while now - t0 < Duration::from_secs(1) {
            if let Some(wait) = p.next(now) {
                assert!(wait <= Duration::from_micros(16_667));
                now += wait + Duration::from_micros(done % 10 * 100);
                p.sent(now);
            }
            done += 1;
            now += Duration::from_micros(200);
        }
        assert!((60..=61).contains(&done), "{done}");
        // one that draws now and then never waits
        for _ in 0..3 {
            now += Duration::from_millis(50);
            assert_eq!(p.next(now), None);
        }
    }

    #[test]
    fn a_signal_does_not_end_the_presenter_through_its_threads() {
        std::thread::spawn(|| {
            let _s = signals().unwrap();
            let blocked = std::thread::spawn(|| unsafe {
                let mut set = std::mem::zeroed();
                libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut set);
                [libc::SIGHUP, libc::SIGUSR1, libc::SIGUSR2, libc::SIGTERM].map(|s| libc::sigismember(&set, s))
            });
            assert_eq!(blocked.join().unwrap(), [1; 4]);
        })
        .join()
        .unwrap();
        let src = include_str!("main.rs");
        let run = &src[src.find("fn run(").unwrap()..];
        assert!(run.lines().nth(1).unwrap().contains("signals()?"), "run() blocks its signals before it does anything else");
    }

    #[test]
    fn the_state_is_what_was_seen() {
        let none = Now { output: "DSI-1".into(), lease: false, window: false, seen: false, off: false, copying: false, refused: None };
        let lease = Now { lease: true, ..none.clone() };
        let window = Now { window: true, ..lease.clone() };
        let seen = Now { seen: true, ..window.clone() };
        for (now, state, why) in [
            (none, Progress::Lent, "hasn't changed over"),
            (lease, Progress::Lent, "hasn't switched its display on"),
            (window.clone(), Progress::Ready, ""),
            (Now { window: false, off: true, ..window.clone() }, Progress::Ready, "is off"),
            (seen.clone(), Progress::Working, ""),
            (Now { off: true, ..seen.clone() }, Progress::Working, "is off"),
            (Now { copying: true, ..seen.clone() }, Progress::Working, "copied"),
            // frames were shown once, and no longer are
            (Now { refused: Some("busy".into()), ..seen }, Progress::Lent, "busy"),
        ] {
            let r = now.report();
            assert!(r.state == state && r.why.contains(why) && r.why.is_empty() == why.is_empty(), "{now:?}: {r:?}");
        }
    }
}
