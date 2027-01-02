//! The panel itself: the home screen draws on the lease mship-screen gives it, whenever it is its turn.
//!
//! The picture is made on the GPU's render node and handed to the display controller as it is (GBM, EGL, atomic flips), in a
//! layout both know (UBWC where there is one). The renderer stays ready while a VM has the panel: coming back costs one
//! picture. Touchscreen and keyboards are read here too ([`super::evdev`]), and the screen timeout runs here ([`super::idle`]).

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use drm::buffer::{DrmFourcc, DrmModifier};
use drm::control::framebuffer;
use gbm::{AsRaw, BufferObject, BufferObjectFlags};
use mship_core::api::Op;
use mship_screen::client::{Borrower, Client, Event};
use mship_screen::kms::{Commit, Kms, Planes};

use super::egl::{Gpu, Losses, Lost};
use super::evdev::Hands;
use super::idle::{self, Idle};
use super::moves::{self, Made, Moves};
use super::pace::Do;
use super::places::Places;
use super::{Options, Stage, cpu_us};
use crate::daemon::Daemon;

const PLATFORM_GBM: khronos_egl::Enum = 0x31D7;
/// with alpha, as Skia wants it; the plane is the lowest one, so nothing shines through
const FORMAT: DrmFourcc = DrmFourcc::Argb8888;
/// a picture the display controller refused: tried again after (s)
const RETRY: f64 = 0.05;
/// after this many flips in a row that never came, one try in this time (s)
const LOSSES: u32 = 3;
const LOSSES_RETRY: f64 = 1.0;

/// What is drawn with and into.
struct Glass {
    gpu: Gpu,
    target: khronos_egl::Surface,
    // after what uses them
    surface: gbm::Surface<()>,
    _gbm: gbm::Device<OwnedFd>,
    px: (u32, u32),
    layouts: Vec<u64>,
    /// made on the lease itself, as there is no render node (a machine without a GPU): it ends with that
    own: bool,
}

impl Glass {
    fn new(k: &Kms) -> Result<Glass, String> {
        let no = |e: std::io::Error| format!("no GPU memory for the screen: {e}");
        let (px, layouts) = (k.size(), k.modifiers(FORMAT));
        let (fd, own) = match render_node() {
            Some(f) => (f, false),
            None => (k.card.0.try_clone().map_err(no)?, true),
        };
        let gbm = gbm::Device::new(fd).map_err(no)?;
        let usage = BufferObjectFlags::SCANOUT | BufferObjectFlags::RENDERING;
        let told = || gbm.create_surface_with_modifiers2(px.0, px.1, FORMAT, layouts.iter().map(|m| DrmModifier::from(*m)), usage).ok();
        // without the plane's layouts Mesa picks one every display controller reads
        let surface = match (!layouts.is_empty()).then(told).flatten() {
            Some(s) => s,
            None => gbm.create_surface(px.0, px.1, FORMAT, usage).map_err(no)?,
        };
        // SAFETY: the device and its surface go after the two made from them (the fields' order)
        let gpu = unsafe { Gpu::new(PLATFORM_GBM, gbm.as_raw() as *mut _, Some(FORMAT as i32)) }?;
        let target = unsafe { gpu.surface(surface.as_raw() as *mut _) }?;
        Ok(Glass { gpu, target, surface, _gbm: gbm, px, layouts, own })
    }

    /// The picture just swapped in, once after each swap. It is the GPU's again when dropped.
    fn front(&self) -> Result<BufferObject<()>, String> {
        // SAFETY: called once after each swap
        unsafe { self.surface.lock_front_buffer() }.map_err(|e| format!("no finished picture: {e}"))
    }

    /// It, as the display controller knows it.
    fn framebuffer(&self, k: &Kms, bo: &BufferObject<()>) -> Result<framebuffer::Handle, String> {
        let (size, modifier, n) = ((bo.width(), bo.height()), u64::from(bo.modifier()), bo.plane_count() as i32);
        let r = if self.own {
            // SAFETY: on every DRM driver a handle is its u32
            let planes: Vec<_> = (0..n).map(|i| (unsafe { bo.handle_for_plane(i).u32_ }, bo.offset(i), bo.stride_for_plane(i))).collect();
            k.add_own(size, FORMAT, modifier, &planes)
        } else {
            let fds: Result<Vec<_>, _> = (0..n).map(|i| bo.fd_for_plane(i).map(|fd| (fd, bo.offset(i), bo.stride_for_plane(i)))).collect();
            k.add_fb(&Planes { size, format: FORMAT as u32, modifier, fds: fds.map_err(|e| format!("the picture can't be passed on: {e}"))? })
        };
        r.map_err(|e| format!("the display controller refuses the picture: {e}"))
    }
}

impl Drop for Glass {
    fn drop(&mut self) {
        self.gpu.close(self.target);
    }
}

/// The GPU is through with it: nobody writes into its memory any more.
fn ready(bo: &BufferObject<()>) -> bool {
    let Ok(fd) = bo.fd() else { return false };
    let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one descriptor, ours
    unsafe { libc::poll(&mut p, 1, 0) == 1 && p.revents & libc::POLLIN != 0 }
}

/// The clock the kernel tells flips and fences by.
fn monotonic() -> Duration {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid place for the answer
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

fn render_node() -> Option<OwnedFd> {
    let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri").ok()?.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().contains("/renderD")).collect();
    nodes.sort();
    let open = |p: &std::path::PathBuf| File::options().read(true).write(true).custom_flags(libc::O_CLOEXEC).open(p).ok();
    nodes.iter().find_map(open).map(Into::into)
}

struct Picture {
    bo: BufferObject<()>,
    fb: framebuffer::Handle,
    /// for the debug log
    made: Option<Made>,
}

/// The panel while we have it.
struct Loan {
    kms: Kms,
    /// the few buffers that come back again and again, until the surface goes
    fbs: HashMap<usize, framebuffer::Handle>,
    /// of a surface that is gone; the last one may still be on the panel
    stale: Vec<framebuffer::Handle>,
    /// the pictures on the panel and before it
    places: Places<Picture>,
    /// which lease since the start, and whether its last commit set the mode
    number: u32,
    modeset: bool,
    moves: Moves,
    /// its first picture since it is ours or lit is to be told
    first: bool,
}

struct Panel {
    stage: Stage,
    screen: Borrower,
    loan: Option<Loan>,
    /// it is lit
    on: bool,
    glass: Option<Glass>,
    hands: Option<Hands>,
    idle: Option<Idle>,
    /// nothing is drawn before then: a rest within a motion, or a refused picture
    wait: Option<f64>,
    /// mship-screen knows whether something lies over the home screen
    inside: Option<bool>,
    losses: Losses,
    /// since the start: leases, and flips that never came
    leases: u32,
    unsaid: u32,
}

pub fn run(daemon: Box<dyn Daemon>, o: &Options) -> Result<(), String> {
    let output = mship_core::device::panel_output();
    let mut screen = Borrower::new(mship_screen::UI);
    screen.want(Some(output));
    let mut stage = Stage::new(daemon, o);
    // until the lease says it; what comes from the daemon is taken from the start
    stage.resize(mship_core::device::panel().map_or((1080, 2160), |p| (p.width, p.height)));
    let idle = o.timeout.then(|| Idle::new(idle::setting));
    let mut p = Panel { stage, screen, loan: None, on: false, glass: None, hands: None, idle, wait: None, inside: None, losses: Losses::default(), leases: 0, unsaid: 0 };
    let r = p.rounds();
    // what was drawn with the context goes first
    p.loan = None;
    p.stage.forget();
    r
}

impl Loan {
    /// A refresh of the panel (s).
    fn refresh(&self) -> f64 {
        1.0 / self.kms.mode.vrefresh().max(1) as f64
    }
}

impl Panel {
    fn rounds(&mut self) -> Result<(), String> {
        loop {
            self.news()?;
            // after the news: switched off meanwhile, it would light the panel again
            self.send();
            let now = self.stage.now();
            self.wait.take_if(|t| *t <= now);
            if let Some(i) = self.hands.as_mut().and_then(|h| h.keys.repeated(now)) {
                self.stage.input(i, now);
            }
            match self.stage.turn(self.can()) {
                Do::Draw => {
                    // making ready may have taken seconds: switched off meanwhile, a picture would light the panel again
                    self.news()?;
                    if !self.can() {
                        continue;
                    }
                    let mut lost = self.picture(now).err();
                    while let Some(l) = lost.take() {
                        std::thread::sleep(Duration::from_secs_f64(self.losses.again(l, self.stage.now())?));
                        lost = self.anew().err().map(Lost::ours);
                    }
                }
                // no flip tells the next refresh, the clock does
                Do::Beat => self.wait = self.loan.as_ref().map(|l| self.stage.now() + l.refresh()),
                Do::Nothing => {}
            }
            self.tell();
            self.sleep()?;
        }
    }

    /// The panel takes a picture.
    fn can(&self) -> bool {
        let free = || self.glass.as_ref().is_some_and(|g| g.surface.has_free_buffers());
        self.on && self.wait.is_none() && self.loan.as_ref().is_some_and(|l| l.places.can(free))
    }

    /// What mship-screen says.
    fn news(&mut self) -> Result<(), String> {
        loop {
            let all = self.screen.events();
            if all.is_empty() {
                return Ok(());
            }
            for e in all {
                match e {
                    Event::Lease { fd, on } => {
                        self.lent(fd, on)?;
                        self.inside = None;
                    }
                    Event::Kept { on } => {
                        self.power(on);
                        self.inside = None;
                    }
                    Event::Gone => self.gone(),
                    Event::Power(on) => self.power(on),
                    Event::Shot => {
                        let p = self.shot();
                        self.screen.picture(p);
                    }
                }
            }
        }
    }

    fn lent(&mut self, fd: OwnedFd, on: bool) -> Result<(), String> {
        let kms = match Kms::open(fd, None) {
            Ok(k) => k,
            Err(e) => {
                // (it was taken again at once, or the display is starting anew)
                log::warn!("{e}");
                std::thread::sleep(Duration::from_millis(200));
                self.screen.anew();
                return Ok(());
            }
        };
        log::info!("the panel is ours{}", if on { "" } else { ", and dark" });
        if self.glass.as_ref().is_none_or(|g| g.own || g.px != kms.size() || g.layouts != kms.modifiers(FORMAT)) {
            self.stage.forget();
            self.glass = None;
        }
        self.stage.resize(kms.size());
        self.leases += 1;
        self.loan = Some(Loan { number: self.leases, modeset: false, kms, fbs: HashMap::new(), stale: vec![], places: Places::default(), moves: Moves::default(), first: true });
        if self.glass.is_none() {
            self.anew()?;
        }
        self.on = false;
        self.power(on);
        Ok(())
    }

    /// A new context, renderer and surface for the lease there is.
    fn anew(&mut self) -> Result<(), String> {
        self.stage.forget();
        if let Some(l) = &mut self.loan {
            l.stale.extend(l.fbs.drain().map(|(_, fb)| fb));
            // (one on its way tells its flip all the same)
            l.places.clear();
        }
        self.glass = None;
        let Some(l) = &self.loan else { return Ok(()) };
        let g = Glass::new(&l.kms)?;
        self.stage.prepare(|n| g.gpu.proc(n), g.px)?;
        self.glass = Some(g);
        Ok(())
    }

    fn gone(&mut self) {
        log::info!("the panel is somebody else's");
        self.power(false);
        if let Some(l) = self.loan.take() {
            for fb in l.fbs.into_values().chain(l.stale) {
                l.kms.rm_fb(fb);
            }
            l.kms.forget();
        }
        if self.glass.as_ref().is_some_and(|g| g.own) {
            self.stage.forget();
            self.glass = None;
        }
    }

    /// mship-screen has switched it already, or is about to switch it off.
    fn power(&mut self, on: bool) {
        if on == self.on {
            return;
        }
        (self.on, self.wait) = (on, None);
        if !on {
            if let Some(i) = self.hands.take().and_then(|mut h| h.cancel()) {
                self.stage.input(i, self.stage.now());
            }
            if let Some(l) = &mut self.loan {
                l.places.dark();
            }
            return;
        }
        if let Some(l) = &mut self.loan {
            // the flip that was under way ended with the panel
            l.kms.flips();
            l.kms.flip_pending = false;
            l.places.lit();
            l.first = true;
        }
        self.hands = Some(Hands::open());
        if let Some(i) = &mut self.idle {
            i.touched(self.stage.now());
        }
        // the whole picture, now
        self.stage.app.owe();
        self.stage.pace.spoil();
    }

    /// The stage's scene on the panel, now or after the one that is on its way. `began`: when the UI was asked for it.
    fn picture(&mut self, began: f64) -> Result<(), Lost> {
        let (Some(l), Some(g)) = (&mut self.loan, &self.glass) else { return Ok(()) };
        let (asked, ran) = (self.stage.asked_us, cpu_us());
        self.stage.draw().map_err(Lost::ours)?;
        g.gpu.swap(g.target)?;
        let bo = g.front().map_err(Lost::ours)?;
        let key = bo.as_raw() as usize;
        let fb = match l.fbs.get(&key) {
            Some(fb) => *fb,
            None => *l.fbs.entry(key).or_insert(g.framebuffer(&l.kms, &bo).map_err(Lost::ours)?),
        };
        let refresh = l.refresh();
        let done = self.stage.now();
        l.places.drawn(began, done, refresh);
        let made = log::log_enabled!(log::Level::Debug)
            .then(|| Made { began, done, cpu: (asked + cpu_us() - ran) as f64 / 1e6, fence: bo.fd().ok().and_then(|fd| moves::fence(&fd)) });
        l.places.wait(Picture { bo, fb, made });
        self.send();
        Ok(())
    }

    /// The finished picture to the panel, if that takes one.
    fn send(&mut self) {
        if !self.on {
            return;
        }
        let Some(l) = &mut self.loan else { return };
        let Some(p) = l.places.due() else { return };
        l.modeset = l.kms.sets_mode();
        match l.kms.commit(p.fb, p.bo.width(), p.bo.height()) {
            Commit::Ok => l.places.sent(p, self.stage.now()),
            // switched off or taken just now: mship-screen said so before it did it, and that is read first
            Commit::Failed(e) => {
                log::debug!("a picture was refused: {e}");
                self.wait = Some(self.stage.now() + RETRY);
                self.stage.app.owe();
                self.stage.pace.spoil();
            }
            Commit::Drop => {
                log::warn!("the panel goes back: it refuses every picture");
                self.wait = Some(self.stage.now() + 1.0);
                self.stage.app.owe();
                self.stage.pace.spoil();
                self.screen.anew();
            }
        }
    }

    /// For mship-screen and mothershipd.
    fn tell(&mut self) {
        let inside = self.stage.app.inside();
        if self.loan.is_some() && self.inside != Some(inside) {
            self.screen.inside(inside);
            self.inside = Some(inside);
        }
        let now = self.stage.now();
        if self.on && self.idle.as_mut().is_some_and(|i| i.over(now)) {
            // it answers when the panel is dark, after its fade
            std::thread::spawn(|| {
                let Err(e) = mship_core::client::call(Op::ScreenSet { on: false }) else { return };
                log::warn!("the screen timeout: mothershipd: {e}");
                // without it mship-screen does it
                let dark = |mut c: Client| c.power(&mship_core::device::panel_output(), false);
                if let Err(e) = Client::connect().map_err(|e| e.to_string()).and_then(dark) {
                    log::warn!("the screen timeout: {e}");
                }
            });
        }
    }

    fn sleep(&mut self) -> Result<(), String> {
        let (now, at) = (self.stage.now(), Instant::now());
        let screen = self.screen.due().map(|t| now + t.saturating_duration_since(at).as_secs_f64());
        let lit = self.hands.as_ref().map(|h| h.keys.due());
        let flip = self.loan.as_ref().filter(|_| self.on).and_then(|l| l.places.overdue());
        let more = [screen, self.wait, flip, lit.flatten(), self.idle.as_ref().filter(|_| self.on).and_then(Idle::due)].into_iter().flatten().reduce(f64::min);
        let can = self.can();
        if let Some(l) = self.loan.as_mut().filter(|l| l.places.idle()) {
            let refresh = l.refresh();
            if self.stage.pace.sleep(can, now).is_none_or(|t| t > 3.0 * refresh) {
                l.moves.rest(refresh);
            }
        }
        let mut fds: Vec<(BorrowedFd, i16)> = vec![];
        let (link, kms) = (self.screen.fd(), self.loan.as_ref().map(|l| l.kms.card.as_fd()));
        fds.extend(link.map(|f| (f, libc::POLLIN)));
        fds.extend(kms.map(|f| (f, libc::POLLIN)));
        let flip = link.is_some() as usize;
        let hands = fds.len();
        fds.extend(self.hands.iter().flat_map(Hands::fds).map(|f| (f, libc::POLLIN)));
        let (flip, touched) = {
            let ready = self.stage.sleep(can, more, &fds)?;
            (kms.is_some() && ready[flip], ready[hands..].contains(&true))
        };
        let told = self.loan.as_ref().filter(|_| flip).and_then(|l| l.kms.flipped().last().copied());
        if let Some(l) = &mut self.loan
            && let Some(at) = told
        {
            // when it was, not when we came to read it
            let (now, late) = (self.stage.now(), monotonic().saturating_sub(at).as_secs_f64());
            let at = if late < 1.0 { now - late } else { now };
            l.kms.flip_pending = false;
            let refresh = l.refresh();
            l.places.flipped(at, refresh, |p| ready(&p.bo));
            if let Some(m) = l.places.shown().and_then(|p| p.made.as_ref()) {
                let through = m.fence.as_ref().and_then(moves::through).map(|ns| now - monotonic().saturating_sub(Duration::from_nanos(ns)).as_secs_f64());
                l.moves.seen(m, through, at, refresh);
            }
            l.stale.drain(..).for_each(|fb| l.kms.rm_fb(fb));
            if std::mem::take(&mut l.first) {
                self.screen.shown();
            }
        } else if self.on
            && let Some(l) = &mut self.loan
            && let Some(lost) = l.places.lost(self.stage.now(), |p| ready(&p.bo))
        {
            self.unsaid += 1;
            let many = lost.row >= LOSSES;
            if !many || lost.row == LOSSES || lost.row.is_multiple_of(100) {
                let yes = |b, what| if b { what } else { "" };
                log::error!(
                    "no flip for {:.2} s after a commit: the picture is drawn anew. The panel is lit, lease {}{}{}{}; {} in a row, {} since the start",
                    lost.long,
                    l.number,
                    yes(lost.first, ", the first picture since then"),
                    yes(l.modeset, ", with the mode"),
                    yes(lost.early, ", drawn ahead"),
                    lost.row,
                    self.unsaid
                );
            }
            if many {
                self.wait = Some(self.stage.now() + LOSSES_RETRY);
            }
            l.kms.flip_pending = false;
            self.stage.app.owe();
            self.stage.pace.spoil();
        }
        if touched && let Some(h) = &mut self.hands {
            let now = self.stage.now();
            let v = h.read(self.stage.screen.px, self.stage.theme.layout.width_dp, now);
            if let Some(i) = self.idle.as_mut().filter(|_| !v.is_empty()) {
                i.touched(now);
            }
            v.into_iter().for_each(|i| self.stage.input(i, now));
        }
        Ok(())
    }

    /// The picture on the panel as a PNG, in memory.
    fn shot(&mut self) -> Result<OwnedFd, String> {
        let Some(g) = self.glass.as_ref().filter(|_| self.on && self.loan.is_some()) else { return Err("the screen is off".into()) };
        if self.stage.app.secret() {
            return Err("a password can be read on it".into());
        }
        let png = self.stage.picture(|n| g.gpu.proc(n))?;
        // SAFETY: a new descriptor that nobody else has
        let fd = unsafe { libc::memfd_create(c"shot".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(format!("no memory for the picture: {}", std::io::Error::last_os_error()));
        }
        let mut f = unsafe { File::from_raw_fd(fd) };
        f.write_all(&png).map_err(|e| format!("no memory for the picture: {e}"))?;
        Ok(f.into())
    }
}
