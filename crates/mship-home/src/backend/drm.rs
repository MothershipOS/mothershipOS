//! The panel itself, without a compositor: a prototype for docs/sway-plan.md, behind the feature `drm`.
//!
//! It has the picture (GBM, EGL, page flips) and the touchscreen (evdev). It lacks what the plan lists after that: leases for
//! VMs, screen off, the external display, a keyboard.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::OpenOptionsExt;

use drm::Device as _;
use drm::buffer::DrmFourcc;
use drm::control::{Device as _, Event, Mode, PageFlipFlags, connector, crtc, framebuffer};
use gbm::{AsRaw, BufferObject, BufferObjectFlags};
use mship_liquid::geom::vec2;

use super::egl::Gpu;
use super::finger::{Finger, Who};
use super::pace::Do;
use super::{Options, Stage};
use crate::daemon::Daemon;
use crate::input::Input;

const PLATFORM_GBM: khronos_egl::Enum = 0x31D7;
/// with alpha, as Skia wants it; the plane is the lowest one, so nothing shines through
const FORMAT: DrmFourcc = DrmFourcc::Argb8888;

#[derive(Debug)]
struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for Card {}
impl drm::control::Device for Card {}

/// The connected connector of this name, its best mode, and a CRTC for it.
fn find(card: &Card, output: &str) -> Result<(connector::Handle, crtc::Handle, Mode), String> {
    let no = |e: std::io::Error| format!("the display controller doesn't answer: {e}");
    let all = card.resource_handles().map_err(no)?;
    for c in all.connectors() {
        let info = card.get_connector(*c, false).map_err(no)?;
        if format!("{}-{}", info.interface().as_str(), info.interface_id()) != output {
            continue;
        }
        let mode = *info.modes().first().ok_or(format!("{output} has no mode: nothing is connected"))?;
        // the one it has (the boot logo's), else any that fits
        let now = info.current_encoder().and_then(|e| card.get_encoder(e).ok()).and_then(|e| e.crtc());
        let fits = || info.encoders().iter().filter_map(|e| card.get_encoder(*e).ok()).flat_map(|e| all.filter_crtcs(e.possible_crtcs())).next();
        return Ok((*c, now.or_else(fits).ok_or(format!("{output}: no display pipe is free"))?, mode));
    }
    Err(format!("there is no display {output}"))
}

/// What is drawn into, and its pictures as the display controller knows them.
struct Target {
    // in the order they have to go
    surface: gbm::Surface<()>,
    gbm: gbm::Device<Card>,
    fbs: HashMap<usize, framebuffer::Handle>,
}

impl Target {
    fn new(card: Card, px: (u32, u32)) -> Result<Target, String> {
        let gbm = gbm::Device::new(card).map_err(|e| format!("no GPU memory for the screen: {e}"))?;
        let surface = gbm
            .create_surface(px.0, px.1, FORMAT, BufferObjectFlags::SCANOUT | BufferObjectFlags::RENDERING)
            .map_err(|e| format!("no GPU memory for the screen: {e}"))?;
        Ok(Target { surface, gbm, fbs: HashMap::new() })
    }

    /// The picture just swapped in, once after each swap. It is the GPU's again when dropped.
    fn picture(&self) -> Result<BufferObject<()>, String> {
        // SAFETY: called once after each swap
        unsafe { self.surface.lock_front_buffer() }.map_err(|e| format!("no finished picture: {e}"))
    }

    /// [`Target::picture`], as the display controller knows it.
    fn front(&mut self) -> Result<(BufferObject<()>, framebuffer::Handle), String> {
        let bo = self.picture()?;
        // the same few buffers come back again and again, until the surface goes
        let key = bo.as_raw() as usize;
        let fb = match self.fbs.get(&key) {
            Some(fb) => *fb,
            None => {
                // without modifiers Mesa picks a layout every display controller reads; UBWC would need them
                let fb = self.gbm.add_framebuffer(&bo, 32, 32).map_err(|e| format!("the display controller refuses the picture: {e}"))?;
                self.fbs.insert(key, fb);
                fb
            }
        };
        Ok((bo, fb))
    }
}

pub fn run(daemon: Box<dyn Daemon>, o: &Options) -> Result<(), String> {
    let panel = mship_core::device::panel().ok_or("this machine has no built-in panel")?;
    let open = |p: &str| File::options().read(true).write(true).custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK).open(p).map_err(|e| format!("{p}: {e}"));
    let card = Card(open(&panel.card)?);
    // whoever shows something there now keeps it: two can't draw on one panel
    card.acquire_master_lock().map_err(|e| format!("the panel belongs to another program (a compositor): {e}"))?;
    let (connector, pipe, mode) = find(&card, &panel.output)?;
    let px = (mode.size().0 as u32, mode.size().1 as u32);
    let mut t = Target::new(card, px)?;
    // SAFETY: the GBM device and its surface live as long as `t`, to the end of this function
    let gpu = unsafe { Gpu::new(PLATFORM_GBM, t.gbm.as_raw() as *mut _, Some(FORMAT as i32)) }?;
    let target = unsafe { gpu.surface(t.surface.as_raw() as *mut _) }?;
    let mut stage = Stage::new(daemon, o);
    stage.resize(px);
    stage.prepare(|n| gpu.proc(n), px)?;
    let mut touch = mship_core::device::touchscreen().and_then(|i| match open(&i.node).and_then(|f| Touch::new(f).map_err(|e| format!("{}: {e}", i.node))) {
        Ok(t) => Some(t),
        Err(e) => {
            log::warn!("touchscreen: {e}");
            None
        }
    });
    // on the panel now, and on its way there
    let (mut shown, mut next): (Option<BufferObject<()>>, Option<BufferObject<()>>) = (None, None);
    let mut beat = false;
    loop {
        match stage.turn(next.is_none() && !beat) {
            Do::Draw => {
                stage.draw()?;
                gpu.swap(target).map_err(|l| l.why)?;
                let (bo, fb) = t.front()?;
                if shown.is_none() {
                    t.gbm.set_crtc(pipe, Some(fb), (0, 0), &[connector], Some(mode)).map_err(|e| format!("the panel doesn't light up: {e}"))?;
                    shown = Some(bo);
                } else {
                    t.gbm.page_flip(pipe, fb, PageFlipFlags::EVENT, None).map_err(|e| format!("the picture doesn't get on the panel: {e}"))?;
                    next = Some(bo);
                }
            }
            Do::Beat => beat = true,
            Do::Nothing => {}
        }
        // a rest within a motion: no flip tells the next refresh, the clock does
        let more = beat.then(|| stage.now() + 1.0 / mode.vrefresh().max(1) as f64);
        let mut fds = vec![(t.gbm.as_fd(), libc::POLLIN)];
        fds.extend(touch.as_ref().map(|t| (t.file.as_fd(), libc::POLLIN)));
        let ready = stage.sleep(next.is_none() && !beat, more, &fds)?;
        if more.is_some_and(|t| t <= stage.now()) {
            beat = false;
        }
        if ready[0] && t.gbm.receive_events().map_err(|e| format!("the display controller: {e}"))?.any(|e| matches!(e, Event::PageFlip(_))) {
            shown = next.take().or(shown);
        }
        if ready.get(1) == Some(&true)
            && let Some(s) = &mut touch
        {
            let width = stage.theme.layout.width_dp;
            match s.read(px, width) {
                Ok(v) => {
                    let now = stage.now();
                    v.into_iter().for_each(|i| stage.input(i, now));
                }
                Err(e) => {
                    log::warn!("touchscreen: {e}");
                    touch = None;
                }
            }
        }
    }
}

const ABS_X: u16 = 0x35;
const ABS_Y: u16 = 0x36;

/// The touchscreen's events (multitouch, type B: a slot per finger).
struct Touch {
    file: File,
    /// its largest x and y
    max: (i32, i32),
    slots: Slots,
}

impl Touch {
    fn new(file: File) -> std::io::Result<Touch> {
        let max = |code: u16| {
            // struct input_absinfo: value, minimum, maximum, ...; EVIOCGABS(code)
            let mut info = [0i32; 6];
            let request = (2u64 << 30) | (24 << 16) | ((b'E' as u64) << 8) | (0x40 + code as u64);
            // SAFETY: the kernel writes one struct input_absinfo
            let r = unsafe { libc::ioctl(file.as_raw_fd(), request as _, info.as_mut_ptr()) };
            if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(info[2].max(1)) }
        };
        let max = (max(ABS_X)?, max(ABS_Y)?);
        Ok(Touch { file, max, slots: Slots::default() })
    }

    fn read(&mut self, px: (u32, u32), width_dp: f32) -> std::io::Result<Vec<Input>> {
        // struct input_event (64-bit): timeval, type u16, code u16, value i32
        let mut b = [0u8; 24 * 64];
        let mut out = vec![];
        loop {
            let n = match self.file.read(&mut b) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(out),
                Err(e) => return Err(e),
            };
            for e in b[..n].chunks_exact(24) {
                let (kind, code) = (u16::from_ne_bytes([e[16], e[17]]), u16::from_ne_bytes([e[18], e[19]]));
                let height_dp = width_dp * px.1 as f32 / px.0 as f32;
                let scale = (width_dp / (self.max.0 + 1) as f32, height_dp / (self.max.1 + 1) as f32);
                out.extend(self.slots.event(kind, code, i32::from_ne_bytes([e[20], e[21], e[22], e[23]]), scale));
            }
        }
    }
}

/// Fingers between two reports of the touchscreen.
#[derive(Default)]
struct Slots {
    at: usize,
    slots: [Slot; 16],
    finger: Finger,
}

#[derive(Default, Clone, Copy)]
struct Slot {
    x: i32,
    y: i32,
    /// down now, and when the last report ended
    down: bool,
    was: bool,
}

impl Slots {
    fn event(&mut self, kind: u16, code: u16, v: i32, scale: (f32, f32)) -> Vec<Input> {
        const SLOT: u16 = 0x2f;
        const TRACKING_ID: u16 = 0x39;
        let mut out = vec![];
        match (kind, code) {
            (3, SLOT) => self.at = (v.max(0) as usize).min(self.slots.len() - 1),
            (3, TRACKING_ID) => self.slots[self.at].down = v >= 0,
            (3, ABS_X) => self.slots[self.at].x = v,
            (3, ABS_Y) => self.slots[self.at].y = v,
            // SYN_REPORT: what was said since the last one counts together
            (0, 0) => {
                for (i, s) in self.slots.iter_mut().enumerate() {
                    let (who, p) = (Who::Touch(i as i32), vec2(s.x as f32 * scale.0, s.y as f32 * scale.1));
                    match (s.was, s.down) {
                        (false, true) => out.extend(self.finger.down(who, p)),
                        (true, true) => out.extend(self.finger.moved(who, p)),
                        (true, false) => out.extend(self.finger.up(who)),
                        (false, false) => {}
                    }
                    s.was = s.down;
                }
            }
            // SYN_DROPPED: events were lost, nobody knows who is still down
            (0, 3) => {
                self.slots = Default::default();
                out.extend(self.finger.cancel());
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_touchscreens_reports_become_fingers() {
        let mut s = Slots::default();
        let mut say = |v: &[(u16, u16, i32)]| v.iter().flat_map(|(k, c, v)| s.event(*k, *c, *v, (0.5, 0.25))).collect::<Vec<_>>();
        // nothing before the report ends
        assert_eq!(say(&[(3, 0x2f, 0), (3, 0x39, 7), (3, ABS_X, 100), (3, ABS_Y, 200)]), []);
        assert_eq!(say(&[(0, 0, 0)]), [Input::Down(vec2(50.0, 50.0))]);
        // a second finger in the next slot is passed on as one more
        let b = vec2(450.0, 225.0);
        let two = [Input::Move(vec2(55.0, 50.0)), Input::Extra(1, crate::input::Touch::Down, b)];
        assert_eq!(say(&[(3, ABS_X, 110), (3, 0x2f, 1), (3, 0x39, 8), (3, ABS_X, 900), (3, ABS_Y, 900), (0, 0, 0)]), two);
        let both = [Input::Up(vec2(55.0, 50.0)), Input::Extra(1, crate::input::Touch::Up, b)];
        assert_eq!(say(&[(3, 0x39, -1), (3, 0x2f, 0), (3, 0x39, -1), (0, 0, 0)]), both);
        // lost events let go
        say(&[(3, 0x39, 9), (0, 0, 0)]);
        assert_eq!(say(&[(0, 3, 0)]), [Input::Cancel]);
    }

    /// The way a picture takes without a window, up to the display controller: drawn into the GPU's memory for screens, and
    /// the buffers go round. On a render node, which can't show anything: whoever has the display keeps it.
    /// `MSHIP_TEST_GPU=/dev/dri/renderD128 cargo test -p mship-home --features drm -- --ignored`
    #[test]
    #[ignore = "needs a GPU: MSHIP_TEST_GPU"]
    fn pictures_without_a_window() {
        let path = std::env::var("MSHIP_TEST_GPU").unwrap();
        assert!(path.contains("render"), "{path} could take the display");
        let card = Card(File::options().read(true).write(true).open(path).unwrap());
        let px = (1080, 2160);
        let t = Target::new(card, px).unwrap();
        let gpu = unsafe { Gpu::new(PLATFORM_GBM, t.gbm.as_raw() as *mut _, Some(FORMAT as i32)) }.unwrap();
        let target = unsafe { gpu.surface(t.surface.as_raw() as *mut _) }.unwrap();
        let o = Options { theme: None, size: px, inset: 0 };
        let mut stage = Stage::new(Box::new(crate::sim::Sim::new("3")), &o);
        stage.resize(px);
        stage.prepare(|n| gpu.proc(n), px).unwrap();
        let (mut shown, mut seen) = (None, std::collections::HashSet::new());
        for _ in 0..8 {
            stage.pace.spoil();
            assert_eq!(stage.turn(true), Do::Draw);
            stage.draw().unwrap();
            gpu.swap(target).unwrap();
            let bo = t.picture().unwrap();
            assert_eq!((bo.width(), bo.height(), bo.format()), (px.0, px.1, FORMAT));
            seen.insert(bo.as_raw() as usize);
            // the one before is free as soon as this one is on the panel
            shown = Some(bo);
        }
        assert!(shown.is_some() && seen.len() <= 4, "{} buffers for one panel", seen.len());
    }
}
