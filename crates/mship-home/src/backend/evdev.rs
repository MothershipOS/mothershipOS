//! The touchscreen and the keyboards themselves (evdev), while the panel is ours and lit: nobody else passes their events on,
//! and while a VM has the panel or it is dark they aren't even open.

use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;

use mship_core::device;
use mship_liquid::geom::vec2;

use super::finger::{Finger, Who};
use super::keys::Keyboard;
use crate::input::Input;

/// Everything there is to touch and to type on.
pub struct Hands {
    touch: Option<(String, Touch)>,
    boards: Vec<(String, File)>,
    pub keys: Keyboard,
    /// /dev/input: a keyboard comes and goes with its cable, the touchscreen's driver may start again
    watch: Option<OwnedFd>,
}

impl Hands {
    pub fn open() -> Hands {
        // watched first, then looked at: none is missed in between
        let watch = mship_core::uevent::inotify(&[("/dev/input", libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB)]);
        let watch = watch.map_err(|e| log::warn!("/dev/input: {e}: a keyboard is found at the next start")).ok();
        let mut h = Hands { touch: None, boards: vec![], keys: Keyboard::new(), watch };
        h.keys.names();
        h.look();
        h
    }

    fn look(&mut self) {
        let all = device::inputs();
        self.boards.retain(|(n, _)| all.iter().any(|i| i.node == *n));
        for i in all.iter().filter(|i| is_board(i)) {
            if !self.boards.iter().any(|(n, _)| *n == i.node)
                && let Some(f) = node(&i.node)
            {
                log::info!("keyboard: {}", i.name);
                self.boards.push((i.node.clone(), f));
            }
        }
        if self.touch.is_none()
            && let Some(i) = all.iter().find(|i| i.is_touchscreen())
            && let Some(f) = node(&i.node)
        {
            self.touch = Touch::new(f).map_err(|e| log::warn!("touchscreen {}: {e}", i.node)).ok().map(|t| (i.node.clone(), t));
        }
    }

    pub fn fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        let touch = self.touch.iter().map(|(_, t)| t.file.as_fd());
        touch.chain(self.boards.iter().map(|(_, f)| f.as_fd())).chain(self.watch.iter().map(AsFd::as_fd))
    }

    /// What came. `px`: the panel's size, `width_dp` wide.
    pub fn read(&mut self, px: (u32, u32), width_dp: f32, now: f64) -> Vec<Input> {
        let mut out = vec![];
        if let Some((_, t)) = &mut self.touch {
            match t.read(px, width_dp) {
                Ok(v) => out.extend(v),
                Err(e) => {
                    log::warn!("touchscreen: {e}");
                    out.extend(t.slots.finger.cancel());
                    self.touch = None;
                }
            }
        }
        let keys = &mut self.keys;
        self.boards.retain_mut(|(n, f)| {
            let r = events(f, |kind, code, v| {
                // 2: the kernel's own repeating; ours is [`Keyboard`]'s
                if kind == 1 && v != 2 {
                    out.extend(keys.press(code as u32, v == 1, now));
                }
            });
            if let Err(e) = &r {
                log::info!("keyboard {n}: {e}");
                keys.leave();
            }
            r.is_ok()
        });
        if let Some(w) = &self.watch
            && !mship_core::uevent::poll(&[w.as_raw_fd()], Some(std::time::Duration::ZERO)).is_empty()
        {
            mship_core::uevent::drain(w.as_raw_fd());
            self.look();
        }
        out
    }

    /// Before they are closed: what is down is let go.
    pub fn cancel(&mut self) -> Option<Input> {
        self.touch.as_mut().and_then(|(_, t)| t.slots.finger.cancel())
    }
}

/// Letters, Enter and Space: one to type on, not the phone's buttons or a headset's.
fn is_board(i: &device::Input) -> bool {
    [30, 28, 57].iter().all(|k| i.has_key(*k))
}

fn node(path: &str) -> Option<File> {
    File::options().read(true).custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK).open(path).map_err(|e| log::warn!("{path}: {e}")).ok()
}

/// Every event there is now: its type, code and value.
fn events(f: &mut File, mut each: impl FnMut(u16, u16, i32)) -> std::io::Result<()> {
    // struct input_event (64-bit): timeval, type u16, code u16, value i32
    let mut b = [0u8; 24 * 64];
    loop {
        let n = match f.read(&mut b) {
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) => return Err(e),
        };
        for e in b[..n].chunks_exact(24) {
            each(u16::from_ne_bytes([e[16], e[17]]), u16::from_ne_bytes([e[18], e[19]]), i32::from_ne_bytes([e[20], e[21], e[22], e[23]]));
        }
    }
}

const ABS_X: u16 = 0x35;
const ABS_Y: u16 = 0x36;

/// The touchscreen's events (multitouch, type B: a slot per finger).
pub struct Touch {
    file: File,
    /// its largest x and y
    max: (i32, i32),
    slots: Slots,
}

impl Touch {
    pub fn new(file: File) -> std::io::Result<Touch> {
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

    pub fn read(&mut self, px: (u32, u32), width_dp: f32) -> std::io::Result<Vec<Input>> {
        let height_dp = width_dp * px.1 as f32 / px.0 as f32;
        let scale = (width_dp / (self.max.0 + 1) as f32, height_dp / (self.max.1 + 1) as f32);
        let (slots, mut out) = (&mut self.slots, vec![]);
        events(&mut self.file, |kind, code, v| out.extend(slots.event(kind, code, v, scale)))?;
        Ok(out)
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
}
