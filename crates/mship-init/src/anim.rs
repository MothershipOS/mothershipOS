//! The terminal boot animation: an animated boot sequence drawn on the panel's framebuffer as early as it
//! exists, long before the compositor comes up. It is the earliest thing on the screen, replacing the static
//! bootloader logo with a typed-out terminal boot log in mothershipOS's teal on near-black.
//!
//! Self-contained (std + libc only, like the rest of mship-init): it opens /dev/fb0 directly (the DRM driver's
//! emulated fbdev, `msm-kmsdrmfb`), maps it and writes XRGB8888 pixels with a built-in 8x8 bitmap font. No DRM
//! master, no lease, no KMS: the compositor (sway) takes the panel over DRM later and the fbdev content is simply
//! replaced — so this needs none of mship-presenter's lease machinery. `start()` forks a child that outlives the
//! root switch (like the old splash backlight ramp) and draws until the panel is taken over or a time cap, then
//! exits. It also raises the backlight once a clean frame is up, so the panel is lit from the first frame.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- the framebuffer device

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

#[repr(C)]
#[derive(Default)]
struct Bitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default)]
struct VarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transp: Bitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Default)]
struct FixScreeninfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    kind: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

/// A mapped 32-bpp XRGB8888 framebuffer.
struct Fb {
    base: *mut u8,
    len: usize,
    w: usize,
    h: usize,
    pitch: usize,
}

impl Fb {
    /// Open and map /dev/fb0. Only 32-bpp panels are drawn to (the msm fbdev is XRGB8888); anything else returns
    /// None and the animation is skipped (the panel is harmlessly left as the bootloader left it).
    fn open() -> Option<Fb> {
        let fd = unsafe { libc::open(c"/dev/fb0".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let mut var = VarScreeninfo::default();
        let mut fix = FixScreeninfo::default();
        let ok = unsafe {
            libc::ioctl(fd, FBIOGET_VSCREENINFO, &mut var) == 0 && libc::ioctl(fd, FBIOGET_FSCREENINFO, &mut fix) == 0
        };
        if !ok || var.bits_per_pixel != 32 || var.xres == 0 || var.yres == 0 {
            unsafe { libc::close(fd) };
            return None;
        }
        let len = (fix.line_length as usize * var.yres as usize).max(fix.smem_len as usize);
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        unsafe { libc::close(fd) };
        if p == libc::MAP_FAILED {
            return None;
        }
        Some(Fb { base: p as *mut u8, len, w: var.xres as usize, h: var.yres as usize, pitch: fix.line_length as usize })
    }

    #[inline]
    fn px(&self, x: usize, y: usize, rgb: u32) {
        if x >= self.w || y >= self.h {
            return;
        }
        let off = y * self.pitch + x * 4;
        if off + 4 <= self.len {
            unsafe { std::ptr::write_volatile(self.base.add(off) as *mut u32, rgb) };
        }
    }

    fn fill(&self, rgb: u32) {
        for y in 0..self.h {
            for x in 0..self.w {
                self.px(x, y, rgb);
            }
        }
    }

    /// A filled rectangle (for the cursor block and its erase).
    fn rect(&self, x: usize, y: usize, w: usize, h: usize, rgb: u32) {
        for dy in 0..h {
            for dx in 0..w {
                self.px(x + dx, y + dy, rgb);
            }
        }
    }

    /// One glyph at `scale`; bit 0 of each font row is the leftmost pixel.
    fn glyph(&self, ch: u8, ox: usize, oy: usize, rgb: u32, scale: usize) {
        let g = glyph(ch);
        for (row, bits) in g.iter().enumerate() {
            for col in 0..8 {
                if bits & (1 << col) != 0 {
                    self.rect(ox + col * scale, oy + row * scale, scale, scale, rgb);
                }
            }
        }
    }

    fn text(&self, s: &str, ox: usize, oy: usize, rgb: u32, scale: usize) {
        let mut x = ox;
        for b in s.bytes() {
            self.glyph(b, x, oy, rgb, scale);
            x += 8 * scale;
        }
    }
}

// ---------------------------------------------------------------- the backlight (raised once a frame is up)

fn backlight_dir() -> Option<PathBuf> {
    fs::read_dir("/sys/class/backlight").ok()?.flatten().map(|e| e.path()).filter(|b| b.join("brightness").exists()).min()
}

/// Raise the panel backlight from 0 to `pct`% of max over ~`ms`, evenly in perceived brightness (gamma 2.2) —
/// the same curve the boot-logo fade used. Best-effort.
fn backlight_up(pct: u64, ms: u64) {
    let Some(bl) = backlight_dir() else { return };
    let max: f64 = fs::read_to_string(bl.join("max_brightness")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(4095.0);
    let target = max * pct as f64 / 100.0;
    let steps = 44u32;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let t = t * t * (3.0 - 2.0 * t); // ease in/out
        let v = ((target / max).powf(1.0 / 2.2) * t).powf(2.2) * max;
        let _ = fs::write(bl.join("brightness"), format!("{}", v.round() as u64));
        std::thread::sleep(Duration::from_millis(ms / steps as u64));
    }
}

// ---------------------------------------------------------------- colours and the script

const BG: u32 = 0x08_0a_0e; // near-black
const TITLE: u32 = 0x78_e6_d2; // bright teal
const OK: u32 = 0x5a_c8_aa; // teal
const DIM: u32 = 0x46_78_6e; // muted teal

/// A line of the boot log: text, colour, and whether it is drawn char-by-char (the typed lines) or at once.
struct Line {
    text: &'static str,
    rgb: u32,
}

const LINES: &[Line] = &[
    Line { text: "[ booting mothershipOS ]", rgb: DIM },
    Line { text: "", rgb: DIM },
    Line { text: "> init            pid 1      ok", rgb: OK },
    Line { text: "> watchdog        armed      ok", rgb: OK },
    Line { text: "> usb link        up         ok", rgb: OK },
    Line { text: "> display         kms        ok", rgb: OK },
    Line { text: "> sensors         slpi       ..", rgb: OK },
    Line { text: "> mounting root   mship-root ..", rgb: OK },
];

/// One drawable character with its position/colour, in reveal order.
struct Cell {
    x: usize,
    y: usize,
    ch: u8,
    rgb: u32,
}

/// Lay the script out into cells for the given panel, plus the pen position after each cell (where the cursor
/// sits). Returns (cells, cursor_after, baseline_y of the last line, line_h).
fn layout(fb: &Fb) -> (Vec<Cell>, Vec<(usize, usize)>, usize) {
    let scale = (fb.w / 320).clamp(2, 5); // body glyph scale, panel-relative
    let tscale = scale * 3; // the title
    let pad = fb.w / 24;
    let line_h = 8 * scale + 8;

    // title drawn up front (not part of the typed reveal)
    let mut y = pad + 8 * tscale + line_h; // leave room under the title

    let mut cells = vec![];
    let mut after = vec![(pad, y)]; // cursor start
    for line in LINES {
        let mut x = pad;
        for b in line.text.bytes() {
            cells.push(Cell { x, y, ch: b, rgb: line.rgb });
            x += 8 * scale;
            after.push((x, y));
        }
        y += line_h;
    }
    (cells, after, scale)
}

fn draw_title(fb: &Fb) {
    let scale = (fb.w / 320).clamp(2, 5);
    let pad = fb.w / 24;
    fb.text("mothershipOS", pad, pad, TITLE, scale * 3);
}

// ---------------------------------------------------------------- the font (public-domain font8x8_basic, 0x20..0x7E)

#[inline]
fn glyph(ch: u8) -> &'static [u8; 8] {
    let i = ch.wrapping_sub(0x20) as usize;
    FONT.get(i).unwrap_or(&FONT[0])
}

#[rustfmt::skip]
static FONT: [[u8; 8]; 95] = [
    [0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00], // ' '
    [0x18,0x3C,0x3C,0x18,0x18,0x00,0x18,0x00], // '!'
    [0x36,0x36,0x00,0x00,0x00,0x00,0x00,0x00], // '"'
    [0x36,0x36,0x7F,0x36,0x7F,0x36,0x36,0x00], // '#'
    [0x0C,0x3E,0x03,0x1E,0x30,0x1F,0x0C,0x00], // '$'
    [0x00,0x63,0x33,0x18,0x0C,0x66,0x63,0x00], // '%'
    [0x1C,0x36,0x1C,0x6E,0x3B,0x33,0x6E,0x00], // '&'
    [0x06,0x06,0x03,0x00,0x00,0x00,0x00,0x00], // '\''
    [0x18,0x0C,0x06,0x06,0x06,0x0C,0x18,0x00], // '('
    [0x06,0x0C,0x18,0x18,0x18,0x0C,0x06,0x00], // ')'
    [0x00,0x66,0x3C,0xFF,0x3C,0x66,0x00,0x00], // '*'
    [0x00,0x0C,0x0C,0x3F,0x0C,0x0C,0x00,0x00], // '+'
    [0x00,0x00,0x00,0x00,0x00,0x0C,0x0C,0x06], // ','
    [0x00,0x00,0x00,0x3F,0x00,0x00,0x00,0x00], // '-'
    [0x00,0x00,0x00,0x00,0x00,0x0C,0x0C,0x00], // '.'
    [0x60,0x30,0x18,0x0C,0x06,0x03,0x01,0x00], // '/'
    [0x3E,0x63,0x73,0x7B,0x6F,0x67,0x3E,0x00], // '0'
    [0x0C,0x0E,0x0C,0x0C,0x0C,0x0C,0x3F,0x00], // '1'
    [0x1E,0x33,0x30,0x1C,0x06,0x33,0x3F,0x00], // '2'
    [0x1E,0x33,0x30,0x1C,0x30,0x33,0x1E,0x00], // '3'
    [0x38,0x3C,0x36,0x33,0x7F,0x30,0x78,0x00], // '4'
    [0x3F,0x03,0x1F,0x30,0x30,0x33,0x1E,0x00], // '5'
    [0x1C,0x06,0x03,0x1F,0x33,0x33,0x1E,0x00], // '6'
    [0x3F,0x33,0x30,0x18,0x0C,0x0C,0x0C,0x00], // '7'
    [0x1E,0x33,0x33,0x1E,0x33,0x33,0x1E,0x00], // '8'
    [0x1E,0x33,0x33,0x3E,0x30,0x18,0x0E,0x00], // '9'
    [0x00,0x0C,0x0C,0x00,0x00,0x0C,0x0C,0x00], // ':'
    [0x00,0x0C,0x0C,0x00,0x00,0x0C,0x0C,0x06], // ';'
    [0x18,0x0C,0x06,0x03,0x06,0x0C,0x18,0x00], // '<'
    [0x00,0x00,0x3F,0x00,0x00,0x3F,0x00,0x00], // '='
    [0x06,0x0C,0x18,0x30,0x18,0x0C,0x06,0x00], // '>'
    [0x1E,0x33,0x30,0x18,0x0C,0x00,0x0C,0x00], // '?'
    [0x3E,0x63,0x7B,0x7B,0x7B,0x03,0x1E,0x00], // '@'
    [0x0C,0x1E,0x33,0x33,0x3F,0x33,0x33,0x00], // 'A'
    [0x3F,0x66,0x66,0x3E,0x66,0x66,0x3F,0x00], // 'B'
    [0x3C,0x66,0x03,0x03,0x03,0x66,0x3C,0x00], // 'C'
    [0x1F,0x36,0x66,0x66,0x66,0x36,0x1F,0x00], // 'D'
    [0x7F,0x46,0x16,0x1E,0x16,0x46,0x7F,0x00], // 'E'
    [0x7F,0x46,0x16,0x1E,0x16,0x06,0x0F,0x00], // 'F'
    [0x3C,0x66,0x03,0x03,0x73,0x66,0x7C,0x00], // 'G'
    [0x33,0x33,0x33,0x3F,0x33,0x33,0x33,0x00], // 'H'
    [0x1E,0x0C,0x0C,0x0C,0x0C,0x0C,0x1E,0x00], // 'I'
    [0x78,0x30,0x30,0x30,0x33,0x33,0x1E,0x00], // 'J'
    [0x67,0x66,0x36,0x1E,0x36,0x66,0x67,0x00], // 'K'
    [0x0F,0x06,0x06,0x06,0x46,0x66,0x7F,0x00], // 'L'
    [0x63,0x77,0x7F,0x7F,0x6B,0x63,0x63,0x00], // 'M'
    [0x63,0x67,0x6F,0x7B,0x73,0x63,0x63,0x00], // 'N'
    [0x1C,0x36,0x63,0x63,0x63,0x36,0x1C,0x00], // 'O'
    [0x3F,0x66,0x66,0x3E,0x06,0x06,0x0F,0x00], // 'P'
    [0x1E,0x33,0x33,0x33,0x3B,0x1E,0x38,0x00], // 'Q'
    [0x3F,0x66,0x66,0x3E,0x36,0x66,0x67,0x00], // 'R'
    [0x1E,0x33,0x07,0x0E,0x38,0x33,0x1E,0x00], // 'S'
    [0x3F,0x2D,0x0C,0x0C,0x0C,0x0C,0x1E,0x00], // 'T'
    [0x33,0x33,0x33,0x33,0x33,0x33,0x3F,0x00], // 'U'
    [0x33,0x33,0x33,0x33,0x33,0x1E,0x0C,0x00], // 'V'
    [0x63,0x63,0x63,0x6B,0x7F,0x77,0x63,0x00], // 'W'
    [0x63,0x63,0x36,0x1C,0x1C,0x36,0x63,0x00], // 'X'
    [0x33,0x33,0x33,0x1E,0x0C,0x0C,0x1E,0x00], // 'Y'
    [0x7F,0x63,0x31,0x18,0x4C,0x66,0x7F,0x00], // 'Z'
    [0x1E,0x06,0x06,0x06,0x06,0x06,0x1E,0x00], // '['
    [0x03,0x06,0x0C,0x18,0x30,0x60,0x40,0x00], // '\\'
    [0x1E,0x18,0x18,0x18,0x18,0x18,0x1E,0x00], // ']'
    [0x08,0x1C,0x36,0x63,0x00,0x00,0x00,0x00], // '^'
    [0x00,0x00,0x00,0x00,0x00,0x00,0x00,0xFF], // '_'
    [0x0C,0x0C,0x18,0x00,0x00,0x00,0x00,0x00], // '`'
    [0x00,0x00,0x1E,0x30,0x3E,0x33,0x6E,0x00], // 'a'
    [0x07,0x06,0x06,0x3E,0x66,0x66,0x3B,0x00], // 'b'
    [0x00,0x00,0x1E,0x33,0x03,0x33,0x1E,0x00], // 'c'
    [0x38,0x30,0x30,0x3E,0x33,0x33,0x6E,0x00], // 'd'
    [0x00,0x00,0x1E,0x33,0x3F,0x03,0x1E,0x00], // 'e'
    [0x1C,0x36,0x06,0x0F,0x06,0x06,0x0F,0x00], // 'f'
    [0x00,0x00,0x6E,0x33,0x33,0x3E,0x30,0x1F], // 'g'
    [0x07,0x06,0x36,0x6E,0x66,0x66,0x67,0x00], // 'h'
    [0x0C,0x00,0x0E,0x0C,0x0C,0x0C,0x1E,0x00], // 'i'
    [0x30,0x00,0x30,0x30,0x30,0x33,0x33,0x1E], // 'j'
    [0x07,0x06,0x66,0x36,0x1E,0x36,0x67,0x00], // 'k'
    [0x0E,0x0C,0x0C,0x0C,0x0C,0x0C,0x1E,0x00], // 'l'
    [0x00,0x00,0x33,0x7F,0x7F,0x6B,0x63,0x00], // 'm'
    [0x00,0x00,0x1F,0x33,0x33,0x33,0x33,0x00], // 'n'
    [0x00,0x00,0x1E,0x33,0x33,0x33,0x1E,0x00], // 'o'
    [0x00,0x00,0x3B,0x66,0x66,0x3E,0x06,0x0F], // 'p'
    [0x00,0x00,0x6E,0x33,0x33,0x3E,0x30,0x78], // 'q'
    [0x00,0x00,0x3B,0x6E,0x66,0x06,0x0F,0x00], // 'r'
    [0x00,0x00,0x3E,0x03,0x1E,0x30,0x1F,0x00], // 's'
    [0x08,0x0C,0x3E,0x0C,0x0C,0x2C,0x18,0x00], // 't'
    [0x00,0x00,0x33,0x33,0x33,0x33,0x6E,0x00], // 'u'
    [0x00,0x00,0x33,0x33,0x33,0x1E,0x0C,0x00], // 'v'
    [0x00,0x00,0x63,0x6B,0x7F,0x7F,0x36,0x00], // 'w'
    [0x00,0x00,0x63,0x36,0x1C,0x36,0x63,0x00], // 'x'
    [0x00,0x00,0x33,0x33,0x33,0x3E,0x30,0x1F], // 'y'
    [0x00,0x00,0x3F,0x19,0x0C,0x26,0x3F,0x00], // 'z'
    [0x38,0x0C,0x0C,0x07,0x0C,0x0C,0x38,0x00], // '{'
    [0x18,0x18,0x18,0x00,0x18,0x18,0x18,0x00], // '|'
    [0x07,0x0C,0x0C,0x38,0x0C,0x0C,0x07,0x00], // '}'
    [0x6E,0x3B,0x00,0x00,0x00,0x00,0x00,0x00], // '~'
];

// ---------------------------------------------------------------- the loop

/// How long a char takes to appear (typewriter speed), and the overall caps.
const CPS: u64 = 48; // characters per second revealed
const BLINK_MS: u128 = 450;
const MAX_RUN: Duration = Duration::from_secs(90); // outlives the root switch; then yields to the compositor

fn run(fb: Fb) {
    fb.fill(BG);
    draw_title(&fb);
    // a clean frame is on the panel: now light it up
    backlight_up(55, 600);

    let (cells, after, scale) = layout(&fb);
    let cursor_w = 6 * scale;
    let cursor_h = 8 * scale;
    let start = Instant::now();
    let mut drawn = 0usize; // cells committed to the panel
    let mut cursor_on = false;
    let mut cursor_at = after[0];

    while start.elapsed() < MAX_RUN {
        let elapsed_ms = start.elapsed().as_millis() as u64;
        let target = ((elapsed_ms * CPS / 1000) as usize).min(cells.len());
        // reveal newly-due characters
        if target > drawn {
            // erase the cursor before the pen moves on
            fb.rect(cursor_at.0, cursor_at.1, cursor_w, cursor_h, BG);
            for c in &cells[drawn..target] {
                fb.glyph(c.ch, c.x, c.y, c.rgb, scale);
            }
            drawn = target;
            cursor_at = after[drawn];
            cursor_on = false; // force a redraw below
        }
        // blink the block cursor at the pen
        let want_on = (elapsed_ms as u128 / BLINK_MS) % 2 == 0;
        if want_on != cursor_on {
            fb.rect(cursor_at.0, cursor_at.1, cursor_w, cursor_h, if want_on { OK } else { BG });
            cursor_on = want_on;
        }
        std::thread::sleep(Duration::from_millis(33));
    }
    unsafe { libc::munmap(fb.base.cast(), fb.len) };
}

/// Fork a child that draws the boot animation. Returns immediately; the child polls for the framebuffer (the
/// panel comes up a few seconds into boot), draws, and exits on its own. Never blocks init.
pub fn start() {
    match unsafe { libc::fork() } {
        0 => {
            // wait for the DRM fbdev to appear (display probes a few seconds in), up to ~20 s
            let mut fb = None;
            for _ in 0..200 {
                if Path::new("/dev/fb0").exists() {
                    fb = Fb::open();
                    if fb.is_some() {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if let Some(fb) = fb {
                run(fb);
            }
            unsafe { libc::_exit(0) };
        }
        _ => {}
    }
}
