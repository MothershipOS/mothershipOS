//! The guard against the next miss: everything mothershipOS's sources (and the ports' and VM packages' next to them)
//! need on the phone, found in the sources themselves, must be covered by a check (src/list.rs) or stand in one of the
//! lists of exceptions below with its reason.
//!
//! What it finds: programs (`Command::new`, the functions that wrap it, `timeout <n> <program>`, the units', udev rules',
//! and shell scripts' commands) and paths written in the sources (device nodes, files, folders).
//!
//! What it can't find: names put together at run time, files a library or a downloaded VM package opens (the package
//! says what it needs: mothership-package.json `host_programs`), libraries loaded with dlopen, kernel options, and
//! whether something that is there works (the hardware tests do that: mship-handle-test).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use mship_check::list::{CHECKS, Check, Need};
use mship_core::programs::{HARDWARE_PROGRAMS, PROGRAMS, PROMISED};
use proc_macro2::{Delimiter, TokenStream, TokenTree};

/// Crates that don't run on the phone as part of mothershipOS.
const NOT_SCANNED: &[(&str, &str)] = &[
    ("mship-dev", "runs on the developer's PC"),
    ("mship-check", "the checks themselves"),
    ("mship-handle-test", "the hardware tests: run by hand, they name what they lack themselves"),
    ("mship-testguest", "runs inside the test VM"),
    ("mship-init", "the initramfs: it runs before the root and brings its own programs"),
];

/// Files of scanned crates that aren't the phone's: a test module's own file, the home screen's made-up phone (`--sim`).
fn not_the_phones(file: &str) -> bool {
    file.ends_with("/tests.rs") || file.starts_with("mship-home/src/sim/") || file == "mship-home/src/sim.rs"
}

/// `Command::new(<not a literal>)`: (file, expression) and the function around it, whose callers' first argument is
/// then looked at. A new one fails until it is here.
const WRAPPERS: &[(&str, &str, &str)] = &[
    ("mship-host/src/util.rs", "cmd", "run run_check run_input"),
    ("mship-system/src/main.rs", "cmd", "run"),
    ("mship-shell/src/ui.rs", "cmd", "spawn"),
    ("mship-devices/src/bin/net.rs", "cmd", "run"),
    ("mship-devices/src/bin/wifi.rs", "cmd", "run"),
    ("mship-devices/src/bin/modem/main.rs", "cmd", "run"),
    ("mship-devices/src/bin/sensors/main.rs", "cmd", "run"),
    ("mship-devices/src/bin/fingerprint/firmware.rs", "cmd", "run"),
    ("mship-devices/src/bin/audio.rs", "args", "pw"),
    ("mothershipd/src/session.rs", "cmd", "spawn spawn_in command"),
];

/// A program that isn't a literal where it is started: (file, expression), what it can be, why it is fine.
const NAMED_ELSEWHERE: &[(&str, &str, &[&str], &str)] = &[
    ("mship-system/src/vminstall.rs", "prog", &[], "a VM package's own step; what it runs is its host_programs"),
    ("mothershipd/src/vms.rs", "launcher", &["/usr/local/bin/mship-launch"], "vm.json's launcher comes with the VM's package"),
    ("mship-devices/src/bin/usb.rs", "args", &["/opt/mship-gpu/bin/crosvm"], "timeout 10 crosvm"),
    ("mship-home/src/backend/outside.rs", "shell", &["/usr/local/bin/mship-shell"], "on a PC the one built next to it"),
    ("mship-host/src/bt.rs", "args", &["bluetoothctl"], "timeout's first arguments"),
    ("mship-home/src/term/mod.rs", "set", &["/bin/sh"], "the terminal runs the user's own shell"),
];

/// One package of the images, checked as one (install.tools): packages and scripts use it without listing it.
const COREUTILS: &[&str] = &["basename", "cat", "chmod", "chown", "cp", "cut", "date", "dd", "df", "dirname", "du", "fold", "head", "id", "install", "ln", "ls", "mkdir", "mkfifo", "mktemp", "mv",
    "nproc", "od", "paste", "readlink", "realpath", "rm", "rmdir", "sha256sum", "sleep", "sort", "stat", "sync", "tail", "tee", "timeout", "touch", "tr", "truncate", "uname", "uniq", "wc", "sh"];

/// Programs no check covers, and why.
const PROGRAMS_OK: &[(&str, &str)] = &[
    ("mount", "in every root that booted"),
    ("umount", "with mount"),
    ("/var/lib/mothership/handle-test/mship-handle-test", "the hardware tests: put on the phone to run them, their unit is skipped without"),
    ("logger", "a line in the log, nothing depends on it"),
    ("busybox", "mship-telnet, a developer's door: its failed unit is listed"),
    ("env", "coreutils, with the basic tools"),
    ("foot", "the older pages' terminal, in no image: it goes with mship-shell"),
];

/// Paths no check covers, and why. A path ending in / stands for everything below it.
const PATHS_OK: &[(&str, &str)] = &[
    ("/proc/", "the kernel's"),
    ("/sys/", "the kernel's; the hardware behind it is checked by its probe"),
    ("/tmp", "in every root"),
    ("/usr/share/mothership/build.json", "part of the images; without it the clock has no lower limit"),
    ("/dev/kmsg", "the kernel's log, always there"),
    ("/dev/zero", "always there"),
    ("/dev/urandom", "always there"),
    ("/var/lib/mothership/installed", "made by the first install; each VM's record is checked (vm.<id>.install)"),
    ("/var/lib/mothership/removing", "made by the first removal of a VM"),
    ("/dev/fd/3", "a descriptor of the program itself (/proc/self/fd), always there"),
    ("/dev/vda1", "the VM's, not the phone's"),
    ("/dev/hvc19", "the VM's, not the phone's"),
    ("/mnt/vendor/persist/sensors/", "names in the sensor DSP's own file list, served from /var/lib/mothership/sensors"),
    ("/dev/null", "always there"),
    ("/dev", "devtmpfs, always there"),
    ("/etc", "a folder of every root"),
    ("/usr/bin", "PATH"),
    ("/usr/sbin", "PATH"),
    ("/usr/local/bin", "PATH"),
    ("/usr/local/sbin", "PATH"),
    ("/bin", "PATH"),
    ("/sbin", "PATH"),
    ("/bin/bash", "the user's login shell, in the images"),
    ("/etc/localtime", "written by the region settings"),
    ("/etc/localtime.new", "written by the region settings"),
    ("/etc/timezone", "written by the region settings"),
    ("/etc/modprobe.d/mothership-regdom.conf", "written by the region settings"),
    ("/etc/shadow", "a test of a refused path"),
    ("/etc/systemd/system/", "units the port brings: checked as services"),
    ("/etc/mothership/battery.json", "optional settings, defaults without it"),
    ("/etc/mothership/bt-bridge.json", "optional settings, defaults without it"),
    ("/etc/mothership/cpu.json", "optional settings, defaults without it"),
    ("/etc/mothership/display.json", "optional settings, defaults without it"),
    ("/etc/mothership/gnss.json", "optional settings, defaults without it"),
    ("/etc/mothership/modem.json", "optional settings, defaults without it"),
    ("/etc/mothership/power.json", "optional settings, defaults without it"),
    ("/etc/mothership/region.json", "optional settings, defaults without it"),
    ("/etc/mothership/ssh.json", "optional settings, defaults without it"),
    ("/etc/mothership/usb.json", "optional settings, defaults without it"),
    ("/etc/mothership/wifi-bridge.json", "optional settings, defaults without it"),
    ("/var/lib/mothership/gnss/", "a cache mship-gnss makes itself"),
    ("/var/lib/mothership/fingerprint-loading", "a mark, there only while the reader's driver loads (devices/nio mship-fingerprint-module.service)"),
    ("/var/lib/mothership/rtc-offset", "written by mship-system rtc, with its folder"),
    ("/var/lib/mothership/config/theme.toml", "optional: the user's look of the home screen, the built-in one without it"),
    ("/var/lib/mothership/handle-tests.json", "optional: the hardware tests' result"),
    ("/var/lib/mothership/vm-tests.json", "optional: the hardware tests' result with the user's VMs"),
    ("/var/lib/mship-boot/", "written by mship-system boot-ok, with its folder"),
    ("/run/udev/data", "udev's own; without it the home screen starts 30 s late and its log says so (mship-system session-setup)"),
    ("/run/mship-wayland", "mship_core::sway, which only the older screen's programs use"),
    ("/run/sshd", "sshd's own, made before it is asked to check its settings"),
    ("/run/mship-vm-dnsmasq.pid", "an old release's, removed"),
    ("/usr/share/mothership/guest/", "only for an old Linux VM without a kernel of its own: checked per VM (vm.<id>.files)"),
    ("/usr/local/lib/mothership/", "the port's programs run in its services"),
];

/// Words of scripts that look like programs.
const SCRIPT_WORDS: &[&str] = &["PATH"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Uses {
    Program(String),
    Path(String),
    /// a program started from something this scan can't read
    Opaque(String),
}

type Found = BTreeMap<Uses, BTreeSet<String>>;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn files(dir: &Path, want: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    for p in v {
        if p.is_symlink() || p.file_name().is_some_and(|n| n == "target" || n == ".git") {
            continue;
        }
        if p.is_dir() { files(&p, want, out) } else if want(&p) { out.push(p) }
    }
}

// ---------------------------------------------------------------- Rust sources

/// The text of a string literal.
fn text(t: &TokenTree) -> Option<String> {
    let TokenTree::Literal(l) = t else { return None };
    let s = l.to_string();
    let s = s.strip_prefix('b').or(s.strip_prefix('c')).unwrap_or(&s);
    if let Some(r) = s.strip_prefix('r') {
        return Some(r.trim_matches('#').trim_matches('"').to_string());
    }
    s.strip_prefix('"')?.strip_suffix('"').map(|s| s.replace("\\\"", "\"").replace("\\n", "\n"))
}

fn is(t: Option<&TokenTree>, s: &str) -> bool {
    match t {
        Some(TokenTree::Ident(i)) => i == s,
        Some(TokenTree::Punct(p)) => s.len() == 1 && s.starts_with(p.as_char()),
        _ => false,
    }
}

/// Without `#[cfg(test)]` items.
fn without_tests(ts: TokenStream) -> Vec<TokenTree> {
    let v: Vec<TokenTree> = ts.into_iter().collect();
    let (mut out, mut i) = (vec![], 0);
    while i < v.len() {
        let test = is(v.get(i), "#") && matches!(v.get(i + 1), Some(TokenTree::Group(g)) if g.stream().to_string().replace(' ', "") == "cfg(test)");
        if test {
            i += 2;
            while i < v.len() {
                let end = is(v.get(i), ";") || matches!(&v[i], TokenTree::Group(g) if g.delimiter() == Delimiter::Brace);
                i += 1;
                if end { break }
            }
            continue;
        }
        out.push(v[i].clone());
        i += 1;
    }
    out
}

struct Source<'a> {
    file: String,
    consts: &'a BTreeMap<String, String>,
    wrappers: BTreeSet<&'static str>,
    out: &'a mut Found,
}

/// `const NAME: &str = "..."` of a crate.
fn consts(v: &[TokenTree], out: &mut BTreeMap<String, String>) {
    for (i, t) in v.iter().enumerate() {
        if let TokenTree::Group(g) = t {
            consts(&without_tests(g.stream()), out);
        }
        if (is(Some(t), "const") || is(Some(t), "static"))
            && let Some(TokenTree::Ident(n)) = v.get(i + 1)
            && let Some(eq) = v[i..].iter().take(14).position(|t| is(Some(t), "="))
            && let Some(s) = v.get(i + eq + 1).and_then(text)
        {
            out.insert(n.to_string(), s);
        }
    }
}

impl Source<'_> {
    fn put(&mut self, u: Uses) {
        self.out.entry(u).or_default().insert(self.file.clone());
    }

    /// The program an argument names: a literal, a constant, the first element of `&[...]`.
    fn program(&self, arg: &[TokenTree]) -> Result<String, String> {
        let arg: Vec<&TokenTree> = arg.iter().filter(|t| !is(Some(t), "&")).collect();
        match arg.as_slice() {
            [TokenTree::Group(g), ..] => {
                let first: Vec<TokenTree> = g.stream().into_iter().take_while(|t| !is(Some(t), ",")).collect();
                self.program(&first)
            }
            [t @ TokenTree::Literal(_)] => text(t).ok_or_else(|| t.to_string()),
            // a constant, also of another module (path::NAME)
            [.., TokenTree::Ident(i)] if self.consts.contains_key(&i.to_string()) => Ok(self.consts[&i.to_string()].clone()),
            [TokenTree::Ident(i), ..] => Err(i.to_string()),
            _ => Err(arg.iter().map(|t| t.to_string()).collect::<String>()),
        }
    }

    fn started(&mut self, args: &[TokenTree], rest: &[TokenTree]) {
        let first: Vec<TokenTree> = args.iter().take_while(|t| !is(Some(t), ",")).cloned().collect();
        match self.program(&first) {
            Ok(p) => {
                if matches!(p.as_str(), "timeout" | "runuser") {
                    self.behind(&args[first.len()..], rest);
                }
                self.put(Uses::Program(p));
            }
            Err(e) => {
                let e = format!("{}: {e}", self.file);
                self.put(Uses::Opaque(e));
            }
        }
    }

    /// `timeout 10 crosvm ...`, `runuser -u USER -- systemctl ...`: the program the program starts. The arguments are
    /// the call's second one or the next `.args([...])`.
    fn behind(&mut self, args: &[TokenTree], rest: &[TokenTree]) {
        let list = args.iter().chain(rest.iter().take(8)).find_map(|t| match t {
            TokenTree::Group(g) if g.delimiter() == Delimiter::Bracket => Some(g.stream()),
            TokenTree::Group(g) => g.stream().into_iter().find_map(|t| match t {
                TokenTree::Group(g) if g.delimiter() == Delimiter::Bracket => Some(g.stream()),
                _ => None,
            }),
            _ => None,
        });
        let words: Vec<TokenTree> = list.into_iter().flatten().filter(|t| !is(Some(t), ",") && !is(Some(t), "&")).collect();
        let from = words.iter().position(|t| text(t).as_deref() == Some("--")).map_or(0, |i| i + 1);
        let skip = |t: &TokenTree| text(t).is_some_and(|s| s.starts_with('-') || s.chars().all(|c| c.is_ascii_digit() || c == '.' || c == 's'));
        match words[from..].iter().find(|t| !skip(t)).map(|t| self.program(std::slice::from_ref(t))) {
            Some(Ok(p)) => self.put(Uses::Program(p)),
            Some(Err(e)) => self.put(Uses::Opaque(format!("{}: {e}", self.file))),
            None => self.put(Uses::Opaque(format!("{}: args", self.file))),
        }
    }

    fn walk(&mut self, v: &[TokenTree]) {
        for (i, t) in v.iter().enumerate() {
            match t {
                TokenTree::Group(g) => self.walk(&without_tests(g.stream())),
                TokenTree::Literal(_) => {
                    if let Some(s) = text(t) {
                        for p in paths(&s) {
                            self.put(Uses::Path(p));
                        }
                    }
                }
                TokenTree::Ident(id) => {
                    let Some(TokenTree::Group(g)) = v.get(i + 1) else { continue };
                    if g.delimiter() != Delimiter::Parenthesis {
                        continue;
                    }
                    let args: Vec<TokenTree> = g.stream().into_iter().collect();
                    let name = id.to_string();
                    let before = |n: usize| i.checked_sub(n).and_then(|p| v.get(p));
                    let new = name == "new" && is(before(1), ":") && is(before(3), "Command");
                    let call = self.wrappers.contains(name.as_str()) && !is(before(1), "fn") && !is(before(1), ".") && !is(before(3), "thread");
                    if (new || call) && !args.is_empty() {
                        self.started(&args, &v[i + 2..]);
                    }
                }
                _ => {}
            }
        }
    }
}

/// The phone paths in a text, up to what is filled in at run time ("/dev/video{nr}" -> "/dev/video").
fn paths(s: &str) -> Vec<String> {
    const ROOTS: &[&str] = &["/dev", "/etc", "/var", "/usr", "/opt", "/lib", "/run", "/root", "/persist", "/home", "/proc", "/sys", "/bin", "/sbin", "/tmp", "/srv", "/mnt", "/boot"];
    let mut out = vec![];
    let start = |i: usize| i == 0 || !s[..i].ends_with(|c: char| c.is_alphanumeric() || "/._-}$".contains(c));
    for (i, _) in s.match_indices('/').filter(|(i, _)| start(*i)) {
        let end = s[i..].find(|c: char| !(c.is_ascii_alphanumeric() || "/._-+@".contains(c))).map_or(s.len(), |e| i + e);
        let p = s[i..end].trim_end_matches(['.', '-']);
        let clean = p.trim_end_matches('/');
        if ROOTS.iter().any(|r| clean == *r || clean.starts_with(&format!("{r}/"))) {
            out.push(clean.to_string());
        }
    }
    out
}

fn rust(crates: &Path) -> Found {
    let mut out = Found::new();
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(crates).unwrap().flatten().map(|e| e.path()).collect();
    dirs.sort();
    for d in dirs {
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        if NOT_SCANNED.iter().any(|(n, _)| *n == name) {
            continue;
        }
        let mut fs = vec![];
        files(&d.join("src"), &|p| p.extension().is_some_and(|e| e == "rs"), &mut fs);
        fs.retain(|f| !not_the_phones(&f.strip_prefix(crates).unwrap().to_string_lossy()));
        // a crate's constants; a file's own come first (several services have a CONF each)
        let parsed: Vec<(String, Vec<TokenTree>)> = fs.iter().map(|f| {
            let t = TokenStream::from_str(&std::fs::read_to_string(f).unwrap()).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
            (f.strip_prefix(crates).unwrap().to_string_lossy().into_owned(), without_tests(t))
        }).collect();
        let mut all = BTreeMap::new();
        parsed.iter().for_each(|(_, v)| consts(v, &mut all));
        for (file, v) in &parsed {
            let mut own = all.clone();
            consts(v, &mut own);
            source(file, v, &own, &mut out);
        }
    }
    out
}

fn source(file: &str, v: &[TokenTree], consts: &BTreeMap<String, String>, out: &mut Found) {
    // the wrappers a file calls: its crate's own, and mship-host's (everything built on it)
    let krate = file.split('/').next().unwrap_or_default();
    let mine = WRAPPERS.iter().filter(|(f, _, _)| {
        let own_bin = !f.contains("/bin/") || *f == file || file.starts_with(&format!("{}/", f.trim_end_matches("/main.rs")));
        f.split('/').next() == Some(krate) && own_bin || f.starts_with("mship-host/") && krate == "mothershipd"
    });
    let wrappers = mine.flat_map(|(_, _, n)| n.split(' ')).collect();
    Source { file: file.into(), consts, wrappers, out }.walk(v);
}

// ---------------------------------------------------------------- units, rules, scripts

const KEYWORDS: &[&str] = &["if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case", "esac", "function", "return", "exit", "set", "local", "export", "readonly", "shift",
    "echo", "printf", "read", "cd", "test", "[", "[[", "true", "false", ":", "exec", "eval", "trap", "wait", "kill", "unset", "source", ".", "{", "}", "!", "command", "type", "umask", "break", "continue", "((", "let", "getopts", "ulimit", "declare", "pwd", "times", "hash"];

/// The commands of a shell text: the first word of every simple command that is a path or looks like a program: one
/// this repository knows ([`PROGRAMS`]), one installed on this computer, or a file system tool by its name. (A
/// heuristic, not a shell: another unknown word is taken for a function or data.)
fn shell(s: &str) -> Vec<String> {
    let listed = |w: &str| PROGRAMS.contains(&w) || HARDWARE_PROGRAMS.iter().any(|(p, _)| *p == w);
    let here = |w: &str| w.len() > 1 && w.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && mship_core::programs::find(w).is_some();
    let tool = |w: &str| ["mkfs", "fsck.", "resize", "mke2fs", "mkswap"].iter().any(|t| w.starts_with(t));
    let own = |w: &str| s.lines().any(|l| l.trim_start().strip_prefix(w).is_some_and(|r| r.trim_start().starts_with("()")));
    let mut out = vec![];
    let mut heredoc: Option<String> = None;
    for line in s.lines().map(str::trim_start).filter(|l| !l.starts_with('#')) {
        if let Some(end) = &heredoc {
            if line.trim() == end { heredoc = None }
            continue;
        }
        if let Some((_, e)) = line.split_once("<<")
            && let Some(e) = e.trim_start_matches(['-', ' ']).split(|c: char| c.is_whitespace() || ";|)".contains(c)).next()
        {
            heredoc = Some(e.trim_matches(['\'', '"']).to_string());
        }
        for part in line.split(['|', ';', '&', '(', ')', '`', '\'', '"']) {
            let mut w = part.split_whitespace().filter(|w| !KEYWORDS.contains(w) && !SCRIPT_WORDS.contains(w));
            let Some(first) = w.find(|w| !(w.contains('=') && !w.starts_with('/'))) else { continue };
            let first = first.trim_start_matches(['-', '+', '@', '!']);
            if (listed(first) || here(first) || tool(first)) && !own(first) || first.starts_with('/') && first.contains("bin/") {
                out.push(first.to_string());
            }
        }
    }
    out
}

/// Everything under a rootfs folder: units' Exec lines, udev rules' RUN, shell scripts.
fn rootfs(root: &Path, label: &str) -> Found {
    let mut out = Found::new();
    let mut fs = vec![];
    files(root, &|_| true, &mut fs);
    for f in fs {
        let Ok(t) = std::fs::read_to_string(&f) else { continue };
        let rel = format!("{label}/{}", f.strip_prefix(root).unwrap().display());
        let cmds: Vec<String> = if t.starts_with("#!") {
            shell(&t)
        } else {
            t.lines().filter_map(|l| {
                let l = l.trim();
                if l.starts_with('#') { return None }
                let exec = l.strip_prefix("Exec").and_then(|r| r.split_once('=')).map(|(_, c)| c.trim_start_matches(['+', '-', '@', '!', ':']));
                let rule = l.split_once("RUN+=\"").map(|(_, r)| r.split('"').next().unwrap_or_default());
                exec.or(rule).and_then(|c| c.split_whitespace().next()).map(String::from)
            }).collect()
        };
        for c in cmds {
            out.entry(Uses::Program(c)).or_default().insert(rel.clone());
        }
    }
    out
}

// ---------------------------------------------------------------- what covers it

/// What the checks answer for: programs (by name) and paths (a folder: everything below it).
fn covered(checks: &[Check]) -> BTreeSet<String> {
    let mut c = BTreeSet::new();
    for k in checks {
        c.extend(k.covers.iter().map(|s| s.to_string()));
        match k.need {
            Need::Program(p) | Need::Exec(p, _) | Need::File(p) | Need::Dir(p) | Need::Node(p) => { c.insert(p.to_string()); }
            Need::Unit(_) | Need::Group(_) | Need::Probe(..) => {}
        }
        if let Need::Unit(u) = k.need {
            // a service that runs has its program: /usr/local/sbin/mship-usb
            c.insert(format!("/usr/local/sbin/{}", u.trim_end_matches(".service")));
        }
    }
    c
}

fn below(p: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('/');
    p == dir || p.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// What neither a check nor an exception answers for.
fn uncovered(found: &Found, checks: &[Check]) -> Vec<String> {
    let c = covered(checks);
    let name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    // a program by its usual path is the program: /usr/bin/env, /sbin/modprobe
    let system = |p: &str| ["/usr/bin/", "/usr/sbin/", "/bin/", "/sbin/"].iter().any(|d| p.strip_prefix(d).is_some_and(|r| !r.contains('/')));
    let program = |p: &str| {
        c.contains(p) || COREUTILS.contains(&p) || system(p) && COREUTILS.contains(&name(p).as_str()) || PROGRAMS_OK.iter().any(|(x, _)| *x == p || *x == name(p)) || system(p) && c.contains(&name(p))
            || WRAPPED_SBIN.iter().any(|x| p == *x)
    };
    let path = |p: &str| {
        c.iter().filter(|x| x.starts_with('/')).any(|x| below(p, x)) || c.contains("/dev/video") && p.starts_with("/dev/video")
            || PATHS_OK.iter().any(|(x, _)| if x.ends_with('/') { below(p, x) } else { p == *x }) || program(p)
            // folders on the way to something covered
            || c.iter().any(|x| x.starts_with('/') && below(x, p))
    };
    found.iter().filter_map(|(u, at)| {
        let at = at.iter().cloned().collect::<Vec<_>>().join(", ");
        match u {
            Uses::Program(p) if !program(p) => Some(format!("program {p} ({at})")),
            Uses::Path(p) if !path(p) => Some(format!("path {p} ({at})")),
            Uses::Opaque(e) => {
                let (f, x) = e.split_once(": ").unwrap_or((e, ""));
                let known = WRAPPERS.iter().any(|(wf, wx, _)| *wf == f && *wx == x) || NAMED_ELSEWHERE.iter().any(|(nf, nx, _, _)| *nf == f && *nx == x);
                (!known).then(|| format!("a program this test can't read: {e}: add it to WRAPPERS or NAMED_ELSEWHERE"))
            }
            _ => None,
        }
    }).collect()
}

/// Programs of the release that other checks see at work.
const WRAPPED_SBIN: &[&str] = &["/usr/local/sbin/mship-system"];

fn sources() -> Found {
    let mut f = rust(&repo().join("crates"));
    for (file, _, can_be, _) in NAMED_ELSEWHERE {
        for p in *can_be {
            f.entry(Uses::Program(p.to_string())).or_default().insert(file.to_string());
        }
    }
    for (k, v) in rootfs(&repo().join("dist/rootfs"), "dist/rootfs") {
        f.entry(k).or_default().extend(v);
    }
    f
}

const HOW: &str = "\nAdd a check to crates/mship-check/src/list.rs (what the user can't do without it, and its fix), or an exception with its reason to crates/mship-check/tests/guard.rs.\n";

#[test]
fn everything_the_sources_need_is_checked() {
    let gone = uncovered(&sources(), CHECKS);
    assert!(gone.is_empty(), "\nneeded on the phone, and no check tells when it is missing:\n  {}\n{HOW}", gone.join("\n  "));
}

/// Where mothershipOS keeps things that are no single VM's, or that go without vm-remove, and why. The rest of these
/// folders is a VM's: mship_core::vmdata.
const NOT_A_VMS: &[(&str, &str)] = &[
    ("/var/lib/mothership/vms", "the VMs' folders themselves: a removed one is moved away first"),
    ("/var/lib/mothership/removing", "where it is moved, and deleted"),
    ("/var/lib/mothership/build", "builds under way, removed by themselves; a VM's cut-off download is in PLACES"),
    ("/var/lib/mothership/config", "the folder of the settings, those of a VM are in PLACES and MAPS"),
    ("/var/lib/mothership/config/theme.toml", "the home screen's look"),
    ("/var/lib/mothership/gnss/", "the satellites' data, for every VM"),
    ("/var/lib/mothership/fingerprint-loading", "about the phone's reader: its driver was loading when the phone stopped"),
    ("/var/lib/mothership/modem/", "the modem's own files"),
    ("/var/lib/mothership/sensors/", "the sensor DSP's own files"),
    ("/var/lib/mothership/handle-tests.json", "about the phone"),
    ("/var/lib/mothership/rtc-offset", "the phone's clock"),
    ("/var/lib/mothership/swapfile", "the phone's"),
    ("/var/lib/mship-boot/", "the phone's boot counter"),
    ("/var/cache/mothership/store", "the store's pictures, of what it offers"),
    ("/run/mothership/bt", "a socket per VM folder: the service removes it with the folder"),
    ("/run/mothership/firmware", "the phone's own signed programs, for the kernel"),
    ("/run/mothership/camera", "links per VM folder: the service removes them with the folder"),
    ("/run/mothership/camera-nodes.json", "the video nodes there are: the service drops a VM's with its folder"),
    ("/run/mothership/vmnet", "a VM's network cards: mothershipd takes them down once it has stopped"),
    ("/run/mothership/changing", "the locks of installs and removals: gone with them"),
    ("/run/mothership/handles", "a file per service"),
    ("/run/mothership/audio-lent.json", "who has the sound now: only a running VM"),
    ("/run/mothership/audio-in-call", "the VM in a phone call: the service removes it when the call or the VM ends"),
    ("/run/mothership/audio-alarms.json", "alarms nobody was told of in a phone call; the next call, or the phone's next start, removes what was told"),
    ("/run/mothership/audio-call-test", "root's, for tests; the service removes it when it starts"),
    ("/run/mothership/modem.online", "this start of the phone's modem was switched online: about the modem, no VM"),
    ("/run/mothership/owners.json", "who has the Wi-Fi now: only a running VM"),
    ("/run/mothership/usb-owner", "who has the USB port now: only a running VM"),
    ("/run/mothership/handover.recover", "who has what now: only running VMs"),
    ("/run/mothership/fingerprint.ta", "the reader's, for this boot"),
    ("/run/mothership/screen", "the phone's screen"),
    ("/run/mothership/screen.json", "who has the displays now"),
];

/// Every place written in the sources that keeps something (a service's own control socket doesn't) is a VM's, and goes with it, or is known not to be.
#[test]
fn a_removed_vm_leaves_nothing() {
    use mship_core::vmdata::{MAPS, PLACES};
    let vms: BTreeSet<&str> = PLACES.iter().map(|p| p.split("{vm}").next().unwrap().trim_end_matches(['/', '-'])).chain(MAPS.iter().map(|(f, _)| *f)).collect();
    let known = |p: &str| vms.contains(p) || NOT_A_VMS.iter().any(|(x, _)| if x.ends_with('/') { below(p, x) } else { p == *x });
    let new: Vec<String> = sources().iter().filter_map(|(u, at)| match u {
        Uses::Path(p) if ["/var/lib/", "/var/cache/", "/run/mothership/"].iter().any(|r| p.starts_with(r)) && !p.ends_with(".sock") && !known(p) => Some(format!("{p} ({})", at.iter().cloned().collect::<Vec<_>>().join(", "))),
        _ => None,
    }).collect();
    assert!(new.is_empty(), "\nis something of a VM kept there? Then removing the VM removes it: add it to PLACES in crates/mship-core/src/vmdata.rs. If not, to NOT_A_VMS here, with the reason:\n  {}", new.join("\n  "));
    for (p, why) in NOT_A_VMS {
        assert!(why.len() > 3, "{p}: no reason");
    }
}

/// A miss of 2026-12-28 this scan can see: without its check the test above fails and names it.
#[test]
fn it_would_have_caught_the_config_folder() {
    let without = |id: &str| -> Vec<Check> { CHECKS.iter().filter(|k| k.id != id).copied().collect() };
    let f = sources();
    // the first try to write there
    let g = uncovered(&f, &without("assign.config-folder"));
    assert!(g.iter().any(|g| g.starts_with("path /var/lib/mothership/config/hardware.json (mothershipd/src/handover.rs")), "{g:?}");
}

/// And one planted: every way the sources start a program or name a path is seen.
#[test]
fn it_sees_every_way_to_need_something() {
    let src = r##"
        const TOOL: &str = "tool-const";
        fn f(d: &str) {
            std::process::Command::new("tool-plain").args(["x"]).status();
            Command::new(TOOL).spawn();
            run("tool-wrapped", &["x"]);
            util::run_check("timeout", &["10", "tool-behind", "x"]);
            Command::new("timeout").args(["5", "tool-behind-args"]).output();
            Command::new(made_up).spawn();
            std::fs::read(format!("/dev/new-node{d}"));
            let p = Path::new("/var/lib/mothership/new-folder/x.json");
        }
        #[cfg(test)]
        mod tests { fn t() { Command::new("only-in-a-test"); } }
    "##;
    let v = without_tests(TokenStream::from_str(src).unwrap());
    let (mut c, mut f) = (BTreeMap::new(), Found::new());
    consts(&v, &mut c);
    source("mothershipd/src/x.rs", &v, &c, &mut f);
    let g = uncovered(&f, CHECKS).join("\n");
    for want in ["tool-plain", "tool-const", "tool-wrapped", "tool-behind", "tool-behind-args", "made_up", "/dev/new-node", "/var/lib/mothership/new-folder/x.json"] {
        assert!(g.contains(want), "{want} not seen in:\n{g}");
    }
    assert!(!g.contains("only-in-a-test"));
}

/// Exceptions that nothing uses any more, or that lack a reason, are removed.
#[test]
fn exceptions_are_reasoned_and_used() {
    for (what, why) in PROGRAMS_OK.iter().chain(PATHS_OK).chain(NOT_SCANNED) {
        assert!(why.len() > 3, "{what}: no reason");
    }
    let src: String = {
        let mut fs = vec![];
        files(&repo().join("crates"), &|p| p.extension().is_some_and(|e| e == "rs") && !p.ends_with("tests/guard.rs"), &mut fs);
        fs.iter().map(|f| std::fs::read_to_string(f).unwrap()).collect()
    };
    for (f, x, ..) in WRAPPERS {
        let t = std::fs::read_to_string(repo().join("crates").join(f)).unwrap_or_default();
        assert!(t.contains(&format!("Command::new({x}")), "WRAPPERS: {f} no longer has Command::new({x}..)");
    }
    for (p, _) in PATHS_OK {
        assert!(src.contains(p.trim_end_matches('/')), "PATHS_OK: {p} is no longer in the sources");
    }
}

// ---------------------------------------------------------------- the images

/// What a check looks for by name is in the list the images are built against.
#[test]
fn the_images_have_what_is_checked() {
    for k in CHECKS {
        if let Need::Program(p) = k.need {
            assert!(PROGRAMS.contains(&p) || HARDWARE_PROGRAMS.contains(&(p, k.hardware.unwrap_or_default())), "{}: {p} is not in crates/mship-core/src/programs.rs", k.id);
        }
    }
    for p in PROMISED {
        assert!(PROGRAMS.contains(p), "{p}: promised to VM packages, not in PROGRAMS");
    }
}

/// The devices' ports (devices/).
fn ports() -> Vec<PathBuf> {
    let up = repo().join("devices");
    let mut v: Vec<PathBuf> = std::fs::read_dir(up).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("port.json").is_file()).collect();
    v.sort();
    v
}

fn json(p: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_default()).unwrap_or_default()
}

/// The ports' own units and scripts run only programs the phone gets, and device.json's `hardware` is spelled right.
#[test]
fn ports_next_door() {
    let mut gone = vec![];
    for p in ports() {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let root = p.join("rootfs");
        for g in uncovered(&rootfs(&root, &name), CHECKS) {
            // a port's own programs are in its folder of the release; its services failing is told by unit.<name>
            if !g.contains("program /usr/local/lib/mothership/") {
                gone.push(g);
            }
        }
        let hw = &json(&root.join("etc/mothership/device.json"))["hardware"];
        for (k, v) in hw.as_object().into_iter().flatten() {
            if !mship_check::list::HARDWARE.contains(&k.as_str()) || !(v.is_boolean() || v.is_string()) {
                gone.push(format!("{name}: device.json hardware.{k}: one of {:?}, true, false or why not", mship_check::list::HARDWARE));
            }
        }
    }
    assert!(gone.is_empty(), "\nports (devices/):\n  {}\n{HOW}", gone.join("\n  "));
}

// ---------------------------------------------------------------- VM packages

/// What a VM repository's steps run on the phone, from their sources.
fn vm_steps(repo: &Path) -> BTreeSet<String> {
    let v = json(&repo.join("mothership-package.json"));
    let mut out = BTreeSet::new();
    for step in [v["install"].as_str(), Some("mothership-build")].into_iter().flatten() {
        if let Ok(t) = std::fs::read_to_string(repo.join(step)) {
            out.extend(shell(&t));
        }
        // a step written in Rust: crates/<step>
        let mut fs = vec![];
        files(&repo.join("crates").join(step).join("src"), &|p| p.extension().is_some_and(|e| e == "rs"), &mut fs);
        for f in fs {
            let ts = without_tests(TokenStream::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap());
            let (mut c, mut found) = (BTreeMap::new(), Found::new());
            consts(&ts, &mut c);
            Source { file: String::new(), consts: &c, wrappers: ["run", "run_check", "sh", "cmd"].into(), out: &mut found }.walk(&ts);
            out.extend(found.into_keys().filter_map(|u| if let Uses::Program(p) = u { Some(p) } else { None }));
        }
    }
    out
}

fn vm_repos() -> Vec<PathBuf> {
    let up = repo().join("..");
    let mut v: Vec<PathBuf> = std::fs::read_dir(up).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("mothership-package.json").is_file()).collect();
    v.sort();
    v
}

/// The VM repositories next to this one name every program their steps run (`host_programs`), and the self check
/// covers those: resize.f2fs was one, named only there.
#[test]
fn vm_packages_name_their_programs() {
    let c = covered(CHECKS);
    let mut gone = vec![];
    for r in vm_repos() {
        let name = r.file_name().unwrap().to_string_lossy().into_owned();
        let v = json(&r.join("mothership-package.json"));
        let listed = mship_core::programs::listed(&v["host_programs"]);
        for p in vm_steps(&r) {
            if p == "wget" || COREUTILS.contains(&p.as_str()) { continue } // wget: only tried where there is no curl
            match &listed {
                None => gone.push(format!("{name}: runs {p} and has no host_programs")),
                Some(l) if !l.contains(&p) => gone.push(format!("{name}: runs {p}, not in its host_programs")),
                _ => {}
            }
        }
        // the store's info.txt says the same as the package
        let info = std::fs::read_to_string(r.join("store/info.txt")).unwrap_or_default();
        if let Some(i) = info.lines().find_map(|l| l.strip_prefix("host_programs:"))
            && listed.as_ref().is_none_or(|l| i.split_whitespace().ne(l.iter().map(String::as_str)))
        {
            gone.push(format!("{name}: store/info.txt host_programs differ from mothership-package.json's"));
        }
        for p in listed.unwrap_or_default().iter().filter(|p| !c.contains(*p) && !COREUTILS.contains(&p.as_str())) {
            gone.push(format!("{name}: host_programs {p}: no check covers it"));
        }
    }
    assert!(gone.is_empty(), "\nVM repositories next to this one:\n  {}\n", gone.join("\n  "));
    for p in PROMISED {
        assert!(c.contains(*p) || COREUTILS.contains(p), "promised to VM packages (docs/vm-packages.md), and no check covers {p}");
    }
}

/// The miss that started this: making an Android VM's disk runs resize.f2fs (mship-disk).
#[test]
fn it_would_have_caught_resize_f2fs() {
    let without: Vec<Check> = CHECKS.iter().filter(|k| k.id != "install.resize-f2fs").copied().collect();
    assert!(!covered(&without).contains("resize.f2fs"), "the sources need it: everything_the_sources_need_is_checked fails without the check");
}
