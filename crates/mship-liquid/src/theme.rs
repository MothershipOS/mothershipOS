//! The theme: `theme.toml` (built in, and commented there), and the user's own file over it, value by value.

use std::ffi::OsString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use toml::{Table, Value};

use crate::geom::Color;
use crate::scene::Material;

/// The built-in theme, and the documentation of every value.
pub const BUILT_IN: &str = include_str!("../theme.toml");

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub layout: Layout,
    pub light: Light,
    pub background: Background,
    pub text: TextStyle,
    pub liquid: Liquid,
    pub glass: GlassStyles,
    pub icon: Icon,
    pub motion: Motion,
    pub terminal: Terminal,
    pub graph: GraphStyle,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub width_dp: f32,
    pub margin: f32,
    pub pill_height: f32,
    pub pill_radius: f32,
    pub pill_gap: f32,
    pub icon_size: f32,
    pub launch_size: f32,
    pub edit_size: f32,
    pub touch_min: f32,
    pub round_button: f32,
    pub status_height: f32,
    pub sheet_radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Light {
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub strength: f32,
    pub color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Background {
    pub top: Color,
    pub bottom: Color,
    pub light_a: Color,
    pub light_b: Color,
    pub light_c: Color,
    pub light_strength: f32,
    pub grain: f32,
    pub parallax: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    pub bright: Color,
    pub normal: Color,
    pub dim: Color,
    pub off: Color,
    pub warn: Color,
    pub error: Color,
    pub danger: Color,
    pub glow: f32,
    pub title_dot: f32,
    pub name_dot: f32,
    pub state_dot: f32,
    pub body_dot: f32,
    pub small_dot: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Liquid {
    pub drop: f32,
    pub melt: f32,
    pub edge: f32,
    pub highlight: f32,
    pub depth: f32,
    pub flow_time: f32,
    pub flow_bounce: f32,
    pub flow_spread: f32,
    pub flow_swell: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Icon {
    pub off_saturation: f32,
    pub off_opacity: f32,
    pub asleep_saturation: f32,
    pub asleep_opacity: f32,
    pub symbol_on: Color,
    pub symbol_off: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    pub press_scale: f32,
    pub press_time: f32,
    pub spring_time: f32,
    pub spring_damping: f32,
    pub state_time: f32,
    pub melt_distance: f32,
    pub wave_height: f32,
    pub wave_speed: f32,
    pub scroll_friction: f32,
    pub toast_time: f32,
    pub sheet_up: f32,
    pub sheet_down: f32,
}

/// The curves of what is measured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphStyle {
    pub hz: f32,
    pub seconds: f32,
    pub line: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Terminal {
    pub background: Color,
    pub text: Color,
    pub cursor: Color,
    pub selection: Color,
    pub line: f32,
    pub black: Color,
    pub red: Color,
    pub green: Color,
    pub yellow: Color,
    pub blue: Color,
    pub magenta: Color,
    pub cyan: Color,
    pub white: Color,
    pub bright_black: Color,
    pub bright_red: Color,
    pub bright_green: Color,
    pub bright_yellow: Color,
    pub bright_blue: Color,
    pub bright_magenta: Color,
    pub bright_cyan: Color,
    pub bright_white: Color,
}

impl Terminal {
    /// The 16 colours in the order of their numbers.
    pub fn sixteen(&self) -> [Color; 16] {
        [
            self.black, self.red, self.green, self.yellow, self.blue, self.magenta, self.cyan, self.white,
            self.bright_black, self.bright_red, self.bright_green, self.bright_yellow, self.bright_blue, self.bright_magenta, self.bright_cyan, self.bright_white,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassStyles {
    pub on: Material,
    pub asleep: Material,
    pub off: Material,
    pub failed: Material,
    pub button: Material,
    pub danger: Material,
    pub sheet: Material,
}

impl Default for Theme {
    /// The built-in theme.
    fn default() -> Theme {
        static THEME: OnceLock<Theme> = OnceLock::new();
        THEME
            .get_or_init(|| {
                let mut theme = Theme::ZERO;
                // the tests keep the built-in file free of messages
                let _ = theme.apply(BUILT_IN);
                theme
            })
            .clone()
    }
}

impl Theme {
    /// The built-in theme with the values of `text` over it. A value that makes no sense stays built-in and is told in a
    /// sentence; `Err` only when `text` is no TOML at all.
    pub fn parse(text: &str) -> Result<(Theme, Vec<String>), String> {
        let mut theme = Theme::default();
        let messages = theme.apply(text)?;
        Ok((theme, messages))
    }

    fn apply(&mut self, text: &str) -> Result<Vec<String>, String> {
        let file: Table = text.parse().map_err(|e: toml::de::Error| {
            let at = e.span().map_or(0, |s| s.start).min(text.len());
            let line = 1 + text.as_bytes()[..at].iter().filter(|&&b| b == b'\n').count();
            format!("line {line}: {}", e.message().replace('\n', ", "))
        })?;
        let mut sections = self.sections();
        let names: Vec<&str> = sections.iter().map(|s| s.0).collect();
        let mut given = Vec::new();
        let mut out = Vec::new();
        for (name, value) in &file {
            match value {
                Value::Table(t) if name == "glass" => given.extend(t.iter().map(|(k, v)| (format!("glass.{k}"), v))),
                _ if name.contains('.') => out.push(format!("[{}] is no section: write it without quotes.", short(name))),
                _ => given.push((name.clone(), value)),
            }
        }
        for (name, value) in given {
            let Some((_, section)) = sections.iter_mut().find(|s| s.0 == name) else {
                let what = if value.is_table() { "section" } else { "section or key outside a section" };
                out.push(format!("[{}] is an unknown {what}{}", short(&name), meant(&name, &names)));
                continue;
            };
            let Value::Table(table) = value else {
                out.push(format!("[{name}] has to be a section with keys under it, not {}.", short(&value.to_string())));
                continue;
            };
            let keys = section.keys();
            for (key, value) in table {
                let Some(slot) = section.slot(key) else {
                    out.push(format!("[{name}] {}: unknown key{}", short(key), meant(key, keys)));
                    continue;
                };
                if let Err(allowed) = slot.set(value) {
                    out.push(format!("[{name}] {key} = {}: has to be {allowed}.", short(&value.to_string())));
                }
            }
        }
        Ok(out)
    }
}

/// What the file says, short and on one line, for a message.
fn short(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().take(40) {
        if c.is_control() { out.extend(c.escape_debug()) } else { out.push(c) }
    }
    if s.chars().count() > 40 {
        out.push_str("...");
    }
    out
}

/// The end of a sentence about an unknown name: ", did you mean x?" if one is at most two letters off.
fn meant(name: &str, names: &[&str]) -> String {
    // a very long name is nobody's typo
    if name.len() > 40 {
        return ".".into();
    }
    let distance = |other: &str| {
        let mut row: Vec<usize> = (0..=other.len()).collect();
        for (i, a) in name.bytes().enumerate() {
            let mut left_up = row[0];
            row[0] = i + 1;
            for (j, b) in other.bytes().enumerate() {
                let next = (left_up + usize::from(!a.eq_ignore_ascii_case(&b))).min(row[j] + 1).min(row[j + 1] + 1);
                left_up = std::mem::replace(&mut row[j + 1], next);
            }
        }
        row[other.len()]
    };
    let best = names.iter().map(|n| (distance(n), n)).min();
    best.filter(|b| b.0 <= 2 && b.0 < name.len()).map_or(".".into(), |b| format!(", did you mean {}?", b.1))
}

/// One value of the theme, and what it may be.
enum Slot<'a> {
    Number(&'a mut f32, f32, f32),
    Color(&'a mut Color),
}

impl Slot<'_> {
    /// Takes `value` if it fits, else says what would.
    fn set(self, value: &Value) -> Result<(), String> {
        match self {
            Slot::Number(to, low, high) => {
                // as f32, so that 0.1 is not below 0.1; NaN is in no range
                let n = value.as_float().or_else(|| value.as_integer().map(|i| i as f64)).map(|n| n as f32);
                *to = n.filter(|n| (low..=high).contains(n)).ok_or_else(|| format!("a number from {low} to {high}"))?;
            }
            Slot::Color(to) => *to = value.as_str().and_then(color).ok_or("a colour like \"#rrggbb\" or \"#rrggbbaa\"")?,
        }
        Ok(())
    }
}

fn color(s: &str) -> Option<Color> {
    let hex = s.strip_prefix('#').filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        3 => Some(Color::hex((((n >> 8) * 0x11) << 24) | ((((n >> 4) & 15) * 0x11) << 16) | (((n & 15) * 0x11) << 8) | 255)),
        6 => Some(Color::hex((n << 8) | 255)),
        8 => Some(Color::hex(n)),
        _ => None,
    }
}

trait Section {
    fn keys(&self) -> &'static [&'static str];
    fn slot(&mut self, key: &str) -> Option<Slot<'_>>;
}

/// A section's keys, a number's with its range. A field that is missing here doesn't compile (`ZERO`).
macro_rules! section {
    ($type:ident { $($key:ident $(: $low:literal .. $high:literal)?),* $(,)? }) => {
        impl $type {
            const ZERO: $type = $type { $($key: section!(@zero $($low)?)),* };
        }
        impl Section for $type {
            fn keys(&self) -> &'static [&'static str] {
                &[$(stringify!($key)),*]
            }
            fn slot(&mut self, key: &str) -> Option<Slot<'_>> {
                $(if key == stringify!($key) {
                    return Some(section!(@slot self.$key $(, $low, $high)?));
                })*
                None
            }
        }
    };
    (@zero) => { Color::hex(0) };
    (@zero $low:literal) => { 0.0 };
    (@slot $at:expr) => { Slot::Color(&mut $at) };
    (@slot $at:expr, $low:literal, $high:literal) => { Slot::Number(&mut $at, $low, $high) };
}

section!(Layout {
    width_dp: 240.0..1200.0, margin: 0.0..80.0, pill_height: 48.0..320.0, pill_radius: 0.0..160.0, pill_gap: 0.0..80.0,
    icon_size: 16.0..256.0, launch_size: 24.0..200.0, edit_size: 12.0..160.0, touch_min: 24.0..120.0, round_button: 24.0..200.0,
    status_height: 12.0..120.0, sheet_radius: 0.0..120.0,
});
section!(Light { x: -1.0..1.0, y: -1.0..1.0, height: 0.1..2.0, strength: 0.0..3.0, color });
section!(Background { top, bottom, light_a, light_b, light_c, light_strength: 0.0..1.0, grain: 0.0..0.2, parallax: 0.0..1.0 });
section!(TextStyle {
    bright, normal, dim, off, warn, error, danger, glow: 0.0..1.0, title_dot: 0.5..12.0, name_dot: 0.5..8.0, state_dot: 0.5..8.0, body_dot: 0.5..8.0, small_dot: 0.5..8.0,
});
section!(Liquid {
    drop: 0.3..1.5, melt: 0.0..1.5, edge: 0.1..4.0, highlight: 0.0..1.0, depth: 0.0..1.0, flow_time: 0.05..5.0, flow_bounce: 0.0..1.0,
    flow_spread: 0.0..1.0, flow_swell: 0.0..1.0,
});
section!(Material {
    tint, thickness: 0.0..60.0, bevel: 0.0..80.0, frost: 0.0..1.0, dispersion: 0.0..1.0, rim: 0.0..1.0, gloss: 0.0..1.0,
    saturation: 0.0..3.0, glow, glow_size: 0.0..80.0, shadow: 0.0..1.0,
});
section!(Icon { off_saturation: 0.0..1.0, off_opacity: 0.0..1.0, asleep_saturation: 0.0..1.0, asleep_opacity: 0.0..1.0, symbol_on, symbol_off });
section!(Motion {
    press_scale: 0.5..1.2, press_time: 0.02..2.0, spring_time: 0.05..3.0, spring_damping: 0.1..2.0, state_time: 0.02..5.0,
    melt_distance: 0.0..120.0, wave_height: 0.0..30.0, wave_speed: 0.0..20.0, scroll_friction: 0.1..20.0, toast_time: 0.5..60.0,
    sheet_up: 0.02..3.0, sheet_down: 0.02..3.0,
});
section!(Terminal {
    background, text, cursor, selection, line: 6.0..60.0, black, red, green, yellow, blue, magenta, cyan, white,
    bright_black, bright_red, bright_green, bright_yellow, bright_blue, bright_magenta, bright_cyan, bright_white,
});
section!(GraphStyle { hz: 5.0..60.0, seconds: 3.0..60.0, line: 0.5..8.0 });

impl Theme {
    const ZERO: Theme = Theme {
        layout: Layout::ZERO,
        light: Light::ZERO,
        background: Background::ZERO,
        text: TextStyle::ZERO,
        liquid: Liquid::ZERO,
        glass: GlassStyles {
            on: Material::ZERO,
            asleep: Material::ZERO,
            off: Material::ZERO,
            failed: Material::ZERO,
            button: Material::ZERO,
            danger: Material::ZERO,
            sheet: Material::ZERO,
        },
        icon: Icon::ZERO,
        motion: Motion::ZERO,
        terminal: Terminal::ZERO,
        graph: GraphStyle::ZERO,
    };

    /// The file's sections by their names.
    fn sections(&mut self) -> [(&'static str, &mut dyn Section); 16] {
        [
            ("layout", &mut self.layout),
            ("light", &mut self.light),
            ("background", &mut self.background),
            ("text", &mut self.text),
            ("liquid", &mut self.liquid),
            ("glass.on", &mut self.glass.on),
            ("glass.asleep", &mut self.glass.asleep),
            ("glass.off", &mut self.glass.off),
            ("glass.failed", &mut self.glass.failed),
            ("glass.button", &mut self.glass.button),
            ("glass.danger", &mut self.glass.danger),
            ("glass.sheet", &mut self.glass.sheet),
            ("icon", &mut self.icon),
            ("motion", &mut self.motion),
            ("terminal", &mut self.terminal),
            ("graph", &mut self.graph),
        ]
    }
}

/// Follows one file: poll [`Watch::fd`], then ask [`Watch::changed`]. The folder is watched, not the file, so that a new
/// file renamed over it is seen, and one that comes or goes.
#[derive(Debug)]
pub struct Watch {
    fd: OwnedFd,
    path: PathBuf,
    name: OsString,
    last: Option<String>,
}

impl Watch {
    /// Makes the file's folder if it isn't there yet. Watch first, then read the file: nothing gets lost in between.
    pub fn new(path: impl AsRef<Path>) -> io::Result<Watch> {
        let path = path.as_ref().to_path_buf();
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?.to_os_string();
        let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder)?;
        let folder = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
        // SAFETY: no pointers
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new descriptor that nobody else has
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let events = libc::IN_CLOSE_WRITE | libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_DELETE;
        // SAFETY: a C string that lives through the call
        if unsafe { libc::inotify_add_watch(fd.as_raw_fd(), folder.as_ptr(), events) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Watch { fd, path, name, last: None })
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// The file's text if it is another one than last time; empty when the file is gone (the built-in theme). Never blocks.
    pub fn changed(&mut self) -> Option<String> {
        const HEAD: usize = size_of::<libc::inotify_event>();
        let mut buf = [0u8; 4096];
        let mut ours = false;
        loop {
            // SAFETY: reads at most the buffer's length into it
            let n = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            let mut rest = &buf[..n as usize];
            while rest.len() >= HEAD {
                // SAFETY: a whole header is there; the buffer has no alignment
                let event: libc::inotify_event = unsafe { std::ptr::read_unaligned(rest.as_ptr().cast()) };
                let end = (HEAD + event.len as usize).min(rest.len());
                let name = rest[HEAD..end].split(|&b| b == 0).next().unwrap_or_default();
                // events were lost: one of them may have been ours
                ours |= name == self.name.as_bytes() || event.mask & libc::IN_Q_OVERFLOW != 0;
                rest = &rest[end..];
            }
        }
        if !ours {
            return None;
        }
        // a pipe would block and a huge file is no theme: keep what there is
        let text = match std::fs::metadata(&self.path) {
            Ok(m) if m.is_file() && m.len() <= 1 << 20 => String::from_utf8_lossy(&std::fs::read(&self.path).ok()?).into_owned(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            _ => return None,
        };
        if self.last.as_ref() == Some(&text) {
            return None;
        }
        self.last = Some(text.clone());
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> String {
        let (theme, messages) = Theme::parse(text).unwrap();
        assert_eq!(theme, Theme::default(), "{text}");
        assert_eq!(messages.len(), 1, "{text}: {messages:?}");
        messages[0].clone()
    }

    #[test]
    fn the_built_in_file_has_every_value_and_nothing_else() {
        let mut theme = Theme::ZERO;
        assert_eq!(theme.apply(BUILT_IN), Ok(vec![]));
        let file: Table = BUILT_IN.parse().unwrap();
        for (name, section) in Theme::default().sections() {
            let table = name.split('.').try_fold(&file, |t, part| t.get(part)?.as_table()).unwrap();
            for key in section.keys() {
                assert!(table.contains_key(*key), "[{name}] {key} is missing");
            }
        }
    }

    #[test]
    fn a_file_changes_only_what_it_says() {
        let (theme, messages) = Theme::parse("[layout]\nmargin = 20\n[glass.on]\ntint = \"#abc\"\nfrost = 0.1").unwrap();
        assert!(messages.is_empty(), "{messages:?}");
        let mut expected = Theme::default();
        expected.layout.margin = 20.0;
        expected.glass.on.tint = Color::hex(0xaabbccff);
        expected.glass.on.frost = 0.1;
        assert_eq!(theme, expected);
        assert_eq!(Theme::parse("").unwrap(), (Theme::default(), vec![]));
    }

    #[test]
    fn a_bad_value_stays_built_in_and_is_told() {
        for bad in ["\"16\"", "true", "-1", "81", "nan", "inf", "-inf", "[1]", "{a = 1}", "1979-05-27"] {
            let message = one(&format!("[layout]\nmargin = {bad}"));
            assert!(message.starts_with("[layout] margin = ") && message.ends_with("has to be a number from 0 to 80."), "{message}");
        }
        for bad in ["\"red\"", "\"#12345\"", "\"#gggggg\"", "\"#+12345\"", "\"#\"", "\"ffffff\"", "\"#ééé\"", "7"] {
            assert!(one(&format!("[text]\nbright = {bad}")).contains("has to be a colour"), "{bad}");
        }
        assert_eq!(one("[glass.on]\nfrost = 2"), "[glass.on] frost = 2: has to be a number from 0 to 1.");
    }

    #[test]
    fn unknown_names_are_told_with_the_one_that_was_meant() {
        assert_eq!(one("[layout]\nmargn = 3"), "[layout] margn: unknown key, did you mean margin?");
        assert_eq!(one("[layuot]\nmargin = 3"), "[layuot] is an unknown section, did you mean layout?");
        assert_eq!(one("[glass.of]\nfrost = 1"), "[glass.of] is an unknown section, did you mean glass.off?");
        assert!(one("margin = 3").contains("outside a section"));
        assert!(one("layout = 3").contains("has to be a section"));
        assert!(one("glass = 3").contains("unknown"));
        assert!(one("[\"glass.on\"]\nfrost = 1").contains("without quotes"));
        assert!(!one("[layout]\nsomething_else = 3").contains("did you mean"));
    }

    #[test]
    fn what_is_no_toml_says_the_line() {
        assert!(Theme::parse("[layout]\nmargin = \n").unwrap_err().starts_with("line 2: "));
        assert!(Theme::parse("[layout]\n[layout]").unwrap_err().starts_with("line 2: "));
    }

    #[test]
    fn garbage_never_panics() {
        let bits = ["[", "]", "=", "\"", "#", ".", "\n", " ", "layout", "glass", "margin", "1e999", "-", "{", "}", "é", "\0", "'''", ","];
        let mut seed = 1u64;
        let mut next = move |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..3000 {
            let text: String = (0..next(40)).map(|_| bits[next(bits.len())]).collect();
            let _ = Theme::parse(&text);
            // and the real file with a piece of it somewhere
            let mut at = next(BUILT_IN.len());
            while !BUILT_IN.is_char_boundary(at) {
                at -= 1;
            }
            let _ = Theme::parse(&format!("{}{text}{}", &BUILT_IN[..at], &BUILT_IN[at..]));
        }
        let _ = Theme::parse(&"[".repeat(100_000));
        let _ = Theme::parse(&format!("a = {}", "[".repeat(100_000)));
        let long = "x".repeat(100_000);
        assert!(one(&format!("[layout]\n{long} = 1")).len() < 100);
        assert!(one(&format!("[text]\nbright = \"{long}\"")).len() < 200);
    }

    #[test]
    fn the_watch_sees_writing_renaming_and_deleting() {
        let folder = std::env::temp_dir().join(format!("mship-theme-test-{}", std::process::id()));
        let path = folder.join("theme.toml");
        let mut watch = Watch::new(&path).unwrap();
        assert_eq!(watch.changed(), None);
        std::fs::write(&path, "a = 1").unwrap();
        assert_eq!(watch.changed().as_deref(), Some("a = 1"));
        assert_eq!(watch.changed(), None);
        // truncated and written again before anybody looks
        std::fs::write(&path, "").unwrap();
        std::fs::write(&path, "a = 2").unwrap();
        assert_eq!(watch.changed().as_deref(), Some("a = 2"));
        std::fs::write(folder.join("other"), "b").unwrap();
        assert_eq!(watch.changed(), None);
        std::fs::write(folder.join("new"), "a = 3").unwrap();
        std::fs::rename(folder.join("new"), &path).unwrap();
        assert_eq!(watch.changed().as_deref(), Some("a = 3"));
        std::fs::rename(&path, folder.join("theme.toml~")).unwrap();
        assert_eq!(watch.changed().as_deref(), Some(""));
        std::fs::write(&path, "a = 4").unwrap();
        assert_eq!(watch.changed().as_deref(), Some("a = 4"));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(watch.changed().as_deref(), Some(""));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
