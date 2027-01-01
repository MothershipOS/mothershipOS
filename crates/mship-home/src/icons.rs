//! The VMs' pictures and the symbols.
//!
//! Symbols are our own shapes, tinted by the renderer. A VM's icon is the user's picture, else the package's, else one
//! of our drawings. Pictures from a package are untrusted: they are checked here, before anything draws them.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use mship_liquid::scene::Image;
use resvg::usvg;

/// where the user's own pictures are, next to the VM's settings
const OWN: &str = "/var/lib/mothership/config/vms";
const MAX_BYTES: u64 = 1 << 20;
const MAX_SIDE: u32 = 1024;

macro_rules! svgs {
    ($dir:literal, $($n:literal),* $(,)?) => { [$(($n, include_bytes!(concat!("../icons/", $dir, "/", $n, ".svg")) as &[u8])),*] };
}

static SYMBOL_DATA: &[(&str, &[u8])] = &svgs!(
    "symbols", "settings", "plus", "edit", "play", "show", "wake", "sleep", "stop", "check", "close", "back", "go", "store", "search", "hardware",
    "repair", "remove", "update", "power", "restart", "terminal", "warning", "memory", "wifi-0", "wifi-1", "wifi-2", "wifi-3", "wifi-4",
    "bolt", "dot",
);

/// Every name [`symbol`] knows ("dot" is what an unknown one gets).
pub const SYMBOLS: &[&str] = &[
    "settings", "plus", "edit", "play", "show", "wake", "sleep", "stop", "check", "close", "back", "go", "store", "search", "hardware", "repair",
    "remove", "update", "power", "restart", "terminal", "warning", "memory", "wifi-0", "wifi-1", "wifi-2", "wifi-3", "wifi-4", "bolt",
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
/// else a drawn one. Cheap to call again: files are only read when they changed.
pub fn vm(id: &str, kind: Option<&str>, store_icon: Option<&Path>, vm_dir: Option<&Path>) -> Image {
    find(Path::new(OWN), id, kind, store_icon, vm_dir)
}

fn find(own: &Path, id: &str, kind: Option<&str>, store_icon: Option<&Path>, vm_dir: Option<&Path>) -> Image {
    // an id with a slash in it names no file of the user's
    let own = (!id.contains('/')).then(|| ["png", "svg"].map(|e| own.join(format!("{id}.{e}"))));
    let dir = vm_dir.map(|d| ["icon.png", "icon.svg", "store/icon.png", "store/icon.svg"].map(|f| d.join(f)));
    own.into_iter()
        .flatten()
        .chain(store_icon.map(Path::to_path_buf))
        .chain(dir.into_iter().flatten())
        .find_map(|p| file(&p))
        .unwrap_or_else(|| DRAWN[drawn(id, kind)].clone())
}

type Seen = (Option<SystemTime>, u64, Option<Image>);
static CACHE: LazyLock<Mutex<HashMap<PathBuf, Seen>>> = LazyLock::new(Default::default);

/// The picture in a file, if it is one that may be drawn.
fn file(p: &Path) -> Option<Image> {
    let m = std::fs::metadata(p).ok().filter(|m| m.is_file() && m.len() <= MAX_BYTES)?;
    let (time, len) = (m.modified().ok(), m.len());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, l, i)) = cache.get(p)
        && (*t, *l) == (time, len)
    {
        return i.clone();
    }
    let mut data = Vec::new();
    // (take: it may grow while it is read)
    std::fs::File::open(p).ok()?.take(MAX_BYTES + 1).read_to_end(&mut data).ok()?;
    let ok = data.len() as u64 <= MAX_BYTES && (png_ok(&data) || svg_ok(&data));
    let i = ok.then(|| image(data.into()));
    cache.insert(p.to_path_buf(), (time, len, i.clone()));
    i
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

/// An SVG that stands by itself. No text (there are no fonts: the packages' "17" would be an empty square), no images or
/// links (usvg would read the files they name), no DTD, and not so many copies of copies that drawing takes for ever.
fn svg_ok(d: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(d) else { return false };
    let Ok(doc) = usvg::roxmltree::Document::parse(text) else { return false };
    let (mut elements, mut uses) = (0, 0);
    for n in doc.descendants().filter(|n| n.is_element()) {
        elements += 1;
        uses += (n.tag_name().name() == "use") as u32;
        if matches!(n.tag_name().name(), "text" | "image" | "feImage" | "foreignObject" | "script")
            || n.attributes().any(|a| a.name() == "href" && !a.value().starts_with('#'))
        {
            return false;
        }
    }
    elements <= 4000 && uses <= 24 && usvg::Tree::from_data(d, &usvg::Options::default(), &Default::default()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use resvg::tiny_skia;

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

    #[test]
    fn the_users_picture_comes_first_and_a_changed_one_shows_at_once() {
        let d = dir("own");
        let store = d.join("store.svg");
        std::fs::write(&store, SQUARE).unwrap();
        let a = find(&d, "a", None, Some(&store), None);
        std::fs::write(d.join("a.svg"), SQUARE.replace("123456", "654321")).unwrap();
        let b = find(&d, "a", None, Some(&store), None);
        std::fs::write(d.join("a.svg"), SQUARE.replace("#123456", "red")).unwrap();
        let c = find(&d, "a", None, Some(&store), None);
        assert!(a.key != b.key && b.key != c.key && a.data[..] == *SQUARE.as_bytes());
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
            assert_eq!(find(&d, "x", Some("android"), Some(&p), None), DRAWN[0], "{n}");
        }
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend([0, 1, 0, 0, 0, 1, 0, 0]);
        png.extend(b"IEND\xae\x42\x60\x82");
        assert!(!png_ok(&png));
        std::fs::remove_dir_all(d).unwrap();
    }

    /// All of them on one sheet, to look at: `SHEET=out.png cargo test -p mship-home sheet -- --ignored`
    #[test]
    #[ignore]
    fn sheet() {
        let mut out = tiny_skia::Pixmap::new(1680, 960).unwrap();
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
            put(d, 30 + col * 150 + 104, 590 + row * 130 + 36, 24, false);
        }
        out.save_png(std::env::var("SHEET").expect("SHEET=<file.png>")).unwrap();
    }
}
