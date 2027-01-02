//! The VMs' pictures and the symbols.
//!
//! Symbols are our own shapes, tinted by the renderer. A VM's icon is the user's picture, else the package's, else one
//! of our drawings.
//!
//! Pictures from files are untrusted, and a few KB of SVG can keep a renderer busy for hours. So they never reach ours:
//! only plain SVGs are taken ([`svg_ok`]), and each one is drawn into a small PNG by a child process that is killed if it
//! takes too long. A thread waits for that child, so [`vm`] gives our drawing until the picture is ready ([`collect`]).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, SystemTime};

use mship_liquid::scene::Image;
use resvg::{tiny_skia, usvg};

/// where the user's own pictures are, next to the VM's settings
const OWN: &str = "/var/lib/mothership/config/vms";
const MAX_BYTES: u64 = 1 << 20;
const MAX_SIDE: u32 = 1024;
/// the side of the PNG a picture from a file is drawn into
const SIDE: u32 = 256;
/// for one picture
const LIMIT: Duration = Duration::from_secs(2);
/// what drawing one may take on top of what the program has mapped: the memory is the VMs'
const MEMORY: u64 = 512 << 20;

macro_rules! svgs {
    ($dir:literal, $($n:literal),* $(,)?) => { [$(($n, include_bytes!(concat!("../icons/", $dir, "/", $n, ".svg")) as &[u8])),*] };
}

static SYMBOL_DATA: &[(&str, &[u8])] = &svgs!(
    "symbols",
    "settings", "plus", "edit", "play", "show", "wake", "sleep", "stop", "check", "close", "back", "go", "store", "search", "hardware",
    "repair", "remove", "update", "power", "restart", "terminal", "warning", "memory", "wifi-0", "wifi-1", "wifi-2", "wifi-3", "wifi-4",
    "bolt", "bluetooth", "server", "battery", "display", "brightness", "globe", "clock", "performance", "check-up", "info", "lock", "eye",
    "eye-off", "key", "copy", "paste", "refresh", "download", "pin", "camera", "speaker", "earpiece", "headset", "mic", "cellular", "nfc",
    "usb", "internet", "buttons", "monitor", "touch", "fingerprint", "temperature", "cpu", "gpu", "video", "disk", "network", "phone",
    "computer", "keyboard", "hidden", "calendar", "charger", "fan-cool", "balanced", "fast", "undo", "chevron-down", "chevron-up", "minus",
    "scan", "link", "unlink", "user", "dot", "shift", "shift-lock", "backspace", "enter",
);

/// Every name [`symbol`] knows ("dot" is what an unknown one gets).
pub const SYMBOLS: &[&str] = &[
    "settings", "plus", "edit", "play", "show", "wake", "sleep", "stop", "check", "close", "back", "go", "store", "search", "hardware",
    "repair", "remove", "update", "power", "restart", "terminal", "warning", "memory", "wifi-0", "wifi-1", "wifi-2", "wifi-3", "wifi-4",
    "bolt", "bluetooth", "server", "battery", "display", "brightness", "globe", "clock", "performance", "check-up", "info", "lock", "eye",
    "eye-off", "key", "copy", "paste", "refresh", "download", "pin", "camera", "speaker", "earpiece", "headset", "mic", "cellular", "nfc",
    "usb", "internet", "buttons", "monitor", "touch", "fingerprint", "temperature", "cpu", "gpu", "video", "disk", "network", "phone",
    "computer", "keyboard", "hidden", "calendar", "charger", "fan-cool", "balanced", "fast", "undo", "chevron-down", "chevron-up", "minus",
    "scan", "link", "unlink", "user", "shift", "shift-lock", "backspace", "enter",
];

static SYMBOL_IMAGES: LazyLock<HashMap<&'static str, Image>> =
    LazyLock::new(|| SYMBOL_DATA.iter().map(|&(n, d)| (n, Image { key: format!("symbol:{n}"), data: d.into() })).collect());

/// A symbol by name; a neutral dot for a name there is none of.
pub fn symbol(name: &str) -> Image {
    SYMBOL_IMAGES.get(name).unwrap_or_else(|| &SYMBOL_IMAGES["dot"]).clone()
}

const DRAWN_DATA: [(&str, &[u8]); 7] = svgs!("vm", "android", "ubuntu", "sailfish", "terminal", "orb", "prism", "waves");
static DRAWN: LazyLock<Vec<Image>> = LazyLock::new(|| DRAWN_DATA.iter().map(|&(_, d)| image(d.into())).collect());

/// Which of [`DRAWN`] stands for a VM: by what it is, else one of the abstract three, always the same for an id.
fn drawn(id: &str, kind: Option<&str>) -> usize {
    const KNOWN: &[(&[&str], usize)] = &[
        (&["android", "pixel", "lineage", "graphene"], 0),
        (&["ubuntu"], 1),
        (&["sailfish"], 2),
        (&["debian", "linux", "fedora", "arch", "alpine", "kali", "suse"], 3),
    ];
    // what it says it is counts more than what it is called
    for s in [kind.unwrap_or_default(), id] {
        let s = s.to_lowercase();
        if let Some((_, i)) = KNOWN.iter().find(|(words, _)| words.iter().any(|w| s.contains(w))) {
            return *i;
        }
    }
    4 + (hash(id.as_bytes()) % 3) as usize
}

/// A VM's icon: the user's own picture, the package's (`store_icon`: the store's cached one, then what is in `vm_dir`),
/// else a drawn one. Never waits: files are read and drawn elsewhere, and only when they changed.
pub fn vm(id: &str, kind: Option<&str>, store_icon: Option<&Path>, vm_dir: Option<&Path>) -> Image {
    find(Path::new(OWN), id, kind, store_icon, vm_dir)
}

/// Whether [`vm`] would give another picture for some VM than before the last call: ask again.
pub fn collect() -> bool {
    FRESH.swap(false, SeqCst)
}

/// Whether a picture is on its way, or waits to be collected: look again soon.
pub fn waiting() -> bool {
    PENDING.load(SeqCst) > 0 || FRESH.load(SeqCst)
}

fn find(own: &Path, id: &str, kind: Option<&str>, store_icon: Option<&Path>, vm_dir: Option<&Path>) -> Image {
    // an id with a slash in it names no file of the user's
    let own = (!id.contains('/')).then(|| ["png", "svg"].map(|e| own.join(format!("{id}.{e}"))));
    let dir = vm_dir.map(|d| ["icon.png", "icon.svg", "store/icon.png", "store/icon.svg"].map(|f| d.join(f)));
    own.into_iter()
        .flatten()
        .chain(store_icon.map(Path::to_path_buf))
        .chain(dir.into_iter().flatten())
        // every one is asked for, so that the next in line is there when the first can't be drawn
        .fold(None, |found, p| {
            let i = file(&p);
            found.or(i)
        })
        .unwrap_or_else(|| DRAWN[drawn(id, kind)].clone())
}

type Stamp = (Option<SystemTime>, u64);
type Seen = (Stamp, Option<Image>);
static CACHE: LazyLock<Mutex<HashMap<PathBuf, Seen>>> = LazyLock::new(Default::default);
static PENDING: AtomicUsize = AtomicUsize::new(0);
static FRESH: AtomicBool = AtomicBool::new(false);

fn cache() -> MutexGuard<'static, HashMap<PathBuf, Seen>> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The picture of a file, if it has been drawn; a new or changed file is put in line.
fn file(p: &Path) -> Option<Image> {
    // (is_file: opening a pipe would wait for ever)
    let m = std::fs::metadata(p).ok().filter(|m| m.is_file() && m.len() <= MAX_BYTES)?;
    let stamp = (m.modified().ok(), m.len());
    let mut cache = cache();
    let old = match cache.get(p) {
        Some((s, i)) if *s == stamp => return i.clone(),
        Some((_, i)) => i.clone(),
        None => None,
    };
    // until the new one is drawn the old one stays; one that takes too long isn't tried again before it changes
    cache.insert(p.to_path_buf(), (stamp, old.clone()));
    PENDING.fetch_add(1, SeqCst);
    if WORKER.send((p.to_path_buf(), stamp)).is_err() {
        PENDING.fetch_sub(1, SeqCst);
    }
    old
}

static WORKER: LazyLock<mpsc::Sender<(PathBuf, Stamp)>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel::<(PathBuf, Stamp)>();
    let work = move || {
        for (p, stamp) in rx {
            let i = load(&p);
            if let Some(seen) = cache().get_mut(&p).filter(|s| s.0 == stamp)
                && seen.1 != i
            {
                seen.1 = i;
                FRESH.store(true, SeqCst);
            }
            // after FRESH: [`waiting`] has no gap
            PENDING.fetch_sub(1, SeqCst);
        }
    };
    // (the stack is the child's too)
    if let Err(e) = std::thread::Builder::new().name("icons".into()).stack_size(8 << 20).spawn(work) {
        log::warn!("icons: {e}");
    }
    tx
});

fn load(p: &Path) -> Option<Image> {
    let mut data = Vec::new();
    // (take: it may grow while it is read)
    std::fs::File::open(p).ok()?.take(MAX_BYTES + 1).read_to_end(&mut data).ok()?;
    let png = (data.len() as u64 <= MAX_BYTES).then(|| isolated(LIMIT, || redraw(&data))).flatten();
    if png.is_none() {
        log::warn!("icon {}: can't be drawn", p.display());
    }
    png.map(|d| image(d.into()))
}

/// What `job` gives, run in a child process: unlike a thread it can be killed, and whatever it took goes with it.
///
/// The program has other threads, and a lock one of them held at the fork stays locked in the child. malloc's are fine (glibc
/// takes them around a fork); `job` must not take any other: no stdio, no `LazyLock` or `OnceLock` of ours, and logging is
/// switched off. Should it hang all the same (a panic's message on stderr), it is killed like any slow one.
fn isolated(limit: Duration, job: impl FnOnce() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    let (mut from, to) = std::io::pipe().ok()?;
    let end = Instant::now() + limit;
    // (read here: the child starts as large as we are)
    let mapped = std::fs::read_to_string("/proc/self/statm").ok()?.split(' ').next()?.parse::<u64>().ok()?;
    // SAFETY: sysconf only reads
    let memory = mapped * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64 + MEMORY;
    // SAFETY: the child only computes, writes into the pipe and leaves with _exit (see above for locks)
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return None;
    }
    if pid == 0 {
        if !confine(to.as_raw_fd(), memory) {
            // SAFETY: leaves at once
            unsafe { libc::_exit(1) }
        }
        log::set_max_level(log::LevelFilter::Off);
        // SAFETY: fd 3 is the pipe, and stays open until _exit
        let mut to = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(3) });
        let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).ok().flatten().is_some_and(|d| to.write_all(&d).is_ok());
        // SAFETY: no destructors, no buffers of the parent's written twice
        unsafe { libc::_exit(!ok as i32) }
    }
    drop(to);
    let (mut out, mut part, mut whole) = (Vec::new(), [0; 16 << 10], false);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let mut fd = libc::pollfd { fd: from.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd
        let ready = !left.is_zero() && unsafe { libc::poll(&mut fd, 1, left.as_millis() as i32 + 1) } > 0;
        match ready.then(|| from.read(&mut part)) {
            Some(Ok(0)) => whole = true,
            Some(Ok(n)) => {
                out.extend_from_slice(&part[..n]);
                continue;
            }
            _ => {}
        }
        break;
    }
    let mut status = 0;
    // SAFETY: our own child, not yet waited for
    unsafe {
        if !whole {
            libc::kill(pid, libc::SIGKILL);
        }
        libc::waitpid(pid, &mut status, 0);
    }
    (whole && libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0).then_some(out)
}

/// In the child, before anything else: only stdio and the pipe (as fd 3) stay open (mothershipd's socket, the Wayland
/// connection and the GPU are not its to hold), signals act as usual, and memory and time have an end. Allocates nothing.
fn confine(pipe: RawFd, memory: u64) -> bool {
    // SAFETY: plain system calls on our own process
    unsafe {
        if libc::dup2(pipe, 3) != 3 || libc::syscall(libc::SYS_close_range, 4u32, u32::MAX, 0u32) != 0 {
            return false;
        }
        for signal in 1..32 {
            libc::signal(signal, libc::SIG_DFL);
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        let limit = |what, most| libc::setrlimit(what, &libc::rlimit { rlim_cur: most, rlim_max: most }) == 0;
        // should we die first, nobody else stops it
        libc::alarm(10);
        limit(libc::RLIMIT_AS, memory as libc::rlim_t) && limit(libc::RLIMIT_CPU, 3) && limit(libc::RLIMIT_CORE, 0)
    }
}

/// A checked SVG or PNG as a PNG of [`SIDE`] x [`SIDE`], fitted into its middle.
fn redraw(data: &[u8]) -> Option<Vec<u8>> {
    let mut map = tiny_skia::Pixmap::new(SIDE, SIDE)?;
    let fit = |w: f32, h: f32| {
        let k = (SIDE as f32 / w).min(SIDE as f32 / h);
        tiny_skia::Transform::from_row(k, 0.0, 0.0, k, (SIDE as f32 - w * k) / 2.0, (SIDE as f32 - h * k) / 2.0)
    };
    if png_ok(data) {
        let src = tiny_skia::Pixmap::decode_png(data).ok()?;
        let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        map.draw_pixmap(0, 0, src.as_ref(), &paint, fit(src.width() as f32, src.height() as f32), None);
    } else if svg_ok(data) {
        let tree = usvg::Tree::from_data(data, &usvg::Options::default(), &Default::default()).ok()?;
        resvg::render(&tree, fit(tree.size().width(), tree.size().height()), &mut map.as_mut());
    } else {
        return None;
    }
    map.encode_png().ok()
}

fn image(data: Arc<[u8]>) -> Image {
    Image { key: format!("vm:{:016x}", hash(&data)), data }
}

/// FNV-1a
fn hash(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

/// A PNG of a sane size, whole up to its end.
fn png_ok(d: &[u8]) -> bool {
    let side = |at: usize| d.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(0);
    d.starts_with(b"\x89PNG\r\n\x1a\n")
        && d.get(12..16) == Some(b"IHDR")
        && (1..=MAX_SIDE).contains(&side(16))
        && (1..=MAX_SIDE).contains(&side(20))
        && d.ends_with(b"IEND\xae\x42\x60\x82")
}

/// A plain SVG: shapes, gradients and simple clips. Nothing that repeats other parts (`use`, patterns, masks, markers,
/// filters, dashes, clips in clips), and not much of the rest: such things are how a small file takes hours. No text (there
/// are no fonts: the packages' "17" would be an empty square), no images or links (usvg would read the files they name),
/// no style sheets, no DTD. What gets through may still be slow, which is what the time limit is for.
fn svg_ok(d: &[u8]) -> bool {
    const SHAPES: &[&str] = &["path", "rect", "circle", "ellipse", "line", "polyline", "polygon"];
    const OTHERS: &[&str] = &["svg", "g", "defs", "title", "desc", "metadata", "linearGradient", "radialGradient", "stop", "clipPath"];
    const BANNED: &[&str] = &["filter", "mask", "marker", "dash"];
    let Ok(text) = std::str::from_utf8(d) else { return false };
    let Ok(doc) = usvg::roxmltree::Document::parse(text) else { return false };
    let (mut elements, mut points, mut stops, mut gradients, mut clips, mut clipping) = (0, 0, 0, 0, 0, 0);
    for n in doc.descendants().filter(|n| n.is_element()) {
        // another program's own notes: usvg passes over them
        if n.tag_name().namespace().is_some_and(|s| s != "http://www.w3.org/2000/svg") {
            continue;
        }
        let name = n.tag_name().name();
        let in_clip = n.ancestors().skip(1).any(|a| a.tag_name().name() == "clipPath");
        if !(SHAPES.contains(&name) || OTHERS.contains(&name)) || (in_clip && !SHAPES.contains(&name)) || n.ancestors().count() > 32 {
            return false;
        }
        elements += 1;
        stops += (name == "stop") as usize;
        gradients += name.ends_with("Gradient") as usize;
        clipping += in_clip as usize;
        for a in n.attributes() {
            let (key, value) = (a.name(), a.value());
            let clip = key == "clip-path" || (key == "style" && value.contains("clip-path"));
            if BANNED.iter().any(|b| key.contains(b) || (key == "style" && value.contains(b)))
                || (key == "href" && !(name.ends_with("Gradient") && value.starts_with('#')))
                || (clip && (in_clip || name == "clipPath"))
            {
                return false;
            }
            clips += clip as usize;
            if key == "d" || key == "points" {
                points += value.len();
            }
        }
    }
    elements <= 1000 && points <= 64 << 10 && stops <= 64 && gradients <= 32 && clips <= 16 && clipping <= 16
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQUARE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"><rect width="8" height="8" fill="#123456"/></svg>"##;

    /// how many pixels an SVG touches at 48 x 48
    fn covered(data: &[u8]) -> usize {
        let t = usvg::Tree::from_data(data, &usvg::Options::default(), &Default::default()).expect("an SVG");
        let mut p = tiny_skia::Pixmap::new(48, 48).unwrap();
        let s = 48.0 / t.size().width();
        resvg::render(&t, tiny_skia::Transform::from_scale(s, s), &mut p.as_mut());
        p.pixels().iter().filter(|c| c.alpha() > 0).count()
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mship-icons-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn every_symbol_exists_and_draws_something() {
        for &n in SYMBOLS {
            let i = symbol(n);
            assert_eq!(i.key, format!("symbol:{n}"));
            assert!(covered(&i.data) > 60, "{n}");
        }
        assert_eq!(symbol("no such thing").key, "symbol:dot");
    }

    #[test]
    fn drawn_icons_pass_the_rules_for_foreign_ones_and_fill_their_square() {
        for (n, d) in DRAWN_DATA {
            assert!(svg_ok(d), "{n}");
            assert!(covered(d) > 48 * 48 * 9 / 10, "{n}");
        }
    }

    #[test]
    fn a_vm_is_drawn_by_what_it_is() {
        assert_eq!(drawn("pixelos-17", None), 0);
        assert_eq!(drawn("work", Some("ubuntu-26.04")), 1);
        assert_eq!(drawn("sailfish", None), 2);
        assert_eq!(drawn("debian-13", None), 3);
        assert!((4..7).contains(&drawn("thing", None)));
        assert_eq!(drawn("thing", None), drawn("thing", None));
    }

    /// the icon once nothing is on its way any more
    fn settled(d: &Path, id: &str, store: &Path) -> Image {
        let ask = || find(d, id, Some("android"), Some(store), None);
        ask();
        while PENDING.load(SeqCst) > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        ask()
    }

    #[test]
    fn a_harmless_picture_arrives_as_a_small_png() {
        let d = dir("good");
        let p = d.join("store.svg");
        let clipped = SQUARE.replace("<rect", "<clipPath id=\"c\"><circle cx=\"4\" cy=\"4\" r=\"4\"/></clipPath><rect clip-path=\"url(#c)\"");
        std::fs::write(&p, clipped).unwrap();
        let i = settled(&d, "x", &p);
        assert!(i != DRAWN[0] && png_ok(&i.data));
        // a PNG goes the same way
        let q = d.join("store.png");
        std::fs::write(&q, &i.data).unwrap();
        assert!(png_ok(&settled(&d, "y", &q).data));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_users_picture_comes_first_and_a_changed_one_shows_at_once() {
        let d = dir("own");
        let store = d.join("store.svg");
        std::fs::write(&store, SQUARE).unwrap();
        let a = settled(&d, "a", &store);
        std::fs::write(d.join("a.svg"), SQUARE.replace("123456", "654321")).unwrap();
        let b = settled(&d, "a", &store);
        std::fs::write(d.join("a.svg"), SQUARE.replace("#123456", "red")).unwrap();
        let c = settled(&d, "a", &store);
        assert!(a != DRAWN[0] && a != b && b != c);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_picture_that_may_not_be_drawn_gives_way_to_ours() {
        let d = dir("bad");
        let bad = [
            "not a picture".to_string(),
            SQUARE.replace("<rect", "<text>17</text><rect"),
            SQUARE.replace("<rect", "<image href=\"/etc/passwd\"/><rect"),
            SQUARE.replace("<rect", "<use href=\"other.svg#a\"/><rect"),
            format!("<!DOCTYPE svg [<!ENTITY a \"b\">]>{SQUARE}"),
            SQUARE.replace("</svg>", &format!("{}</svg>", " ".repeat(1 << 20))),
        ];
        for (n, b) in bad.iter().enumerate() {
            let p = d.join(format!("{n}.svg"));
            std::fs::write(&p, b).unwrap();
            assert_eq!(settled(&d, "x", &p), DRAWN[0], "{n}");
        }
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend([0, 1, 0, 0, 0, 1, 0, 0]);
        png.extend(b"IEND\xae\x42\x60\x82");
        assert!(!png_ok(&png));
        // a good header and end around nothing
        let mut broken = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        broken.extend([0, 0, 0, 8, 0, 0, 0, 8, 8, 6, 0, 0, 0]);
        broken.extend(b"IEND\xae\x42\x60\x82");
        let p = d.join("broken.png");
        std::fs::write(&p, broken).unwrap();
        assert_eq!(settled(&d, "x", &p), DRAWN[0]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn files_made_to_take_for_ever_are_refused_at_once() {
        let svg = |body: String| format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 8 8\">{body}</svg>");
        let nested = |kind: &str, paint: &str| {
            let one = |i: usize| {
                let inner = if i < 7 { format!("{paint}=\"url(#a{})\"", i + 1) } else { String::new() };
                let units = if kind == "pattern" { "width=\".01\" height=\".01\"" } else { "" };
                format!("<{kind} id=\"a{i}\" {units}>{}</{kind}>", format!("<rect width=\"8\" height=\"8\" {inner}/>").repeat(8))
            };
            svg((0..8).map(one).collect::<String>() + &format!("<rect width=\"8\" height=\"8\" {paint}=\"url(#a0)\"/>"))
        };
        let markers = svg(format!(
            "<marker id=\"m\"><circle r=\"8\"/></marker><path marker-mid=\"url(#m)\" d=\"M0 0{}\"/>",
            " L1 1".repeat(100_000)
        ));
        let d = dir("slow");
        let start = Instant::now();
        for (n, body) in [nested("pattern", "fill"), nested("mask", "mask"), markers].iter().enumerate() {
            assert!(!svg_ok(body.as_bytes()), "{n}");
            let p = d.join(format!("{n}.svg"));
            std::fs::write(&p, body).unwrap();
            assert_eq!(settled(&d, "x", &p), DRAWN[0], "{n}");
        }
        assert!(start.elapsed() < LIMIT * 2);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_job_that_takes_too_long_is_killed() {
        let start = Instant::now();
        let slow = || {
            std::thread::sleep(Duration::from_secs(60));
            Some(vec![1])
        };
        assert_eq!(isolated(Duration::from_millis(200), slow), None);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(isolated(LIMIT, || Some(vec![7; 100_000])), Some(vec![7; 100_000]));
    }

    #[test]
    fn the_child_holds_nothing_of_ours_and_has_little_memory() {
        let (ours, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        // above 3, which is the pipe in the child
        // SAFETY: a copy of a valid fd, closed by its owner
        let ours = unsafe { std::os::fd::OwnedFd::from_raw_fd(libc::fcntl(ours.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10)) };
        let fd = ours.as_raw_fd();
        // SAFETY: only asks whether the fd is open
        let held = isolated(LIMIT, || Some(vec![(unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0) as u8]));
        assert_eq!(held, Some(vec![0]));
        assert_eq!(isolated(LIMIT, || Some(vec![1; 2 * MEMORY as usize])), None);
    }

    /// All of them on one sheet, to look at: `SHEET=out.png cargo test -p mship-home sheet -- --ignored`
    #[test]
    #[ignore]
    fn sheet() {
        let mut out = tiny_skia::Pixmap::new(1680, 590 + SYMBOL_DATA.len().div_ceil(11) as u32 * 130).unwrap();
        out.fill(tiny_skia::Color::from_rgba8(14, 20, 24, 255));
        let mut put = |data: &[u8], x: u32, y: u32, px: u32, grey: bool| {
            let t = usvg::Tree::from_data(data, &Default::default(), &Default::default()).unwrap();
            let mut p = tiny_skia::Pixmap::new(px, px).unwrap();
            let s = px as f32 / t.size().width();
            resvg::render(&t, tiny_skia::Transform::from_scale(s, s), &mut p.as_mut());
            if grey {
                for c in p.data_mut().chunks_exact_mut(4) {
                    let l = ((c[0] as u32 * 54 + c[1] as u32 * 183 + c[2] as u32 * 19) >> 8) as u8;
                    c[..3].fill(l);
                }
            }
            out.draw_pixmap(x as i32, y as i32, p.as_ref(), &Default::default(), Default::default(), None);
        };
        for (i, (_, d)) in DRAWN_DATA.iter().enumerate() {
            let x = 20 + i as u32 * 236;
            put(d, x, 20, 200, false);
            put(d, x, 240, 200, true);
            put(d, x + 20, 470, 76, false);
            put(d, x + 110, 470, 76, true);
        }
        for (i, (_, d)) in SYMBOL_DATA.iter().enumerate() {
            let (col, row) = (i as u32 % 11, i as u32 / 11);
            put(d, 30 + col * 150, 590 + row * 130, 96, false);
            put(d, 30 + col * 150 + 96, 590 + row * 130 + 8, 48, false);
            put(d, 30 + col * 150 + 108, 590 + row * 130 + 68, 24, false);
        }
        out.save_png(std::env::var("SHEET").expect("SHEET=<file.png>")).unwrap();
    }
}
