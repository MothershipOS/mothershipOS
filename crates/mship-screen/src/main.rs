//! mship-screen: the one who has the displays (lib.rs says how). No arguments; root.
//!
//! - the socket /run/mothership/screen.sock for root and the session's user
//! - what it knows is in /run/mothership/screen.json, and the card's descriptor with systemd: a new process finds the leases as
//!   they were, and no picture goes
//! - MSHIP_SCREEN_SOCKET, MSHIP_SCREEN_STATE, MSHIP_PANEL, MSHIP_SCREEN_SLOW: for a test in a virtual machine

use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mship_core::{backlight, device, fdstore, uevent};
use mship_screen::card::Displays;
use mship_screen::owner::{Conn, Out, Owner, Peer, Pipes};
use mship_screen::owner_keys::{Keys, Press};
use mship_screen::proto::{Ask, Line};

const USER: &str = "mship";
/// how long mothershipd may be away before its keys are looked after here: it is back from an update sooner
const ALONE: Duration = Duration::from_secs(8);
/// more connections than the phone's programs have
const MOST: usize = 64;

struct Client {
    line: Line,
    peer: Peer,
    pid: i32,
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mship-screen: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// The built-in panel: its card registers seconds into the boot, after the GPU.
fn panel() -> Result<device::Panel, String> {
    let start = Instant::now();
    loop {
        if let Some(p) = device::panel() {
            return Ok(p);
        }
        if start.elapsed() > Duration::from_secs(30) {
            return Err("no built-in panel (DSI/eDP connector) after 30 s".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The text console behind us: it neither draws nor hears the keyboard (a login prompt would get what is typed).
fn console() -> Option<std::fs::File> {
    const KDSETMODE: libc::c_ulong = 0x4B3A;
    const KD_GRAPHICS: libc::c_ulong = 1;
    const KDSKBMODE: libc::c_ulong = 0x4B45;
    const K_OFF: libc::c_ulong = 4;
    let f = std::fs::File::options().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_CLOEXEC).open("/dev/tty0").ok()?;
    for (what, request, v) in [("its picture", KDSETMODE, KD_GRAPHICS), ("its keyboard", KDSKBMODE, K_OFF)] {
        if unsafe { libc::ioctl(f.as_raw_fd(), request as _, v) } != 0 {
            println!("the text console: {what}: {}", std::io::Error::last_os_error());
        }
    }
    Some(f)
}

fn user() -> (u32, u32) {
    let name = std::ffi::CString::new(USER).unwrap_or_default();
    // SAFETY: one thread; the record is read at once
    unsafe { libc::getpwnam(name.as_ptr()).as_ref().map_or((0, 0), |p| (p.pw_uid, p.pw_gid)) }
}

/// Who it is; None: nobody we know.
fn peer(s: &UnixStream, user: u32) -> Option<(Peer, i32)> {
    let mut c = libc::ucred { pid: 0, uid: u32::MAX, gid: u32::MAX };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut c).cast(), &mut len) };
    (r == 0 && (c.uid == 0 || c.uid == user)).then(|| (Peer { root: c.uid == 0, home: is_home(c.pid) }, c.pid))
}

fn is_home(pid: i32) -> bool {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
    // after an update the file the process came from is gone
    exe.file_name().is_some_and(|n| n.to_string_lossy().trim_end_matches(" (deleted)") == "mship-home")
}

fn listen() -> Result<UnixListener, String> {
    let path = mship_screen::socket();
    let no = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(no)?;
    }
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path).map_err(no)?;
    l.set_nonblocking(true).map_err(no)?;
    std::os::unix::fs::chown(&path, Some(0), Some(user().1)).map_err(no)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).map_err(no)?;
    Ok(l)
}

/// What was decided, to everybody; somebody who can't be told is gone, which decides something again.
fn tell(owner: &mut Owner<Displays>, clients: &mut BTreeMap<Conn, Client>, now: &dyn Fn() -> f64) {
    loop {
        let out = owner.take();
        if out.is_empty() {
            break;
        }
        for o in out {
            match o {
                Out::Say(c, say, fd) => {
                    if let Some(x) = clients.get(&c)
                        && x.line.send(&say, fd.as_ref().map(|f| f.as_raw_fd())).is_err()
                    {
                        clients.remove(&c);
                        owner.gone(c, now());
                    }
                }
                Out::Kill(c) => {
                    if let Some(x) = clients.get(&c).filter(|x| is_home(x.pid)) {
                        unsafe { libc::kill(x.pid, libc::SIGKILL) };
                    }
                }
                Out::Light => {
                    if let Err(e) = backlight::light_up() {
                        println!("backlight: {e}");
                    }
                }
                Out::Dark(output) => {
                    let ask = Ask::Power { output, on: false };
                    backlight::panel_off(|| owner.hear(0, ask, None, Peer { root: true, home: false }, now()));
                }
            }
        }
    }
}

fn run() -> Result<(), String> {
    let (mut store, mut kept) = fdstore::Store::open();
    let panel = panel()?;
    let state_file = std::env::var_os("MSHIP_SCREEN_STATE").map_or_else(|| PathBuf::from("/run/mothership/screen.json"), PathBuf::from);
    let (card, again): (OwnedFd, bool) = match kept.pop() {
        Some((_, fd)) => (fd, true),
        None => {
            let f = std::fs::File::options().read(true).write(true).custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK).open(&panel.card).map_err(|e| format!("{}: {e}", panel.card))?;
            (f.into(), false)
        }
    };
    let displays = Displays::new(card, &panel.output, again)?;
    if !again && let Err(e) = store.keep("card", displays.card().0.as_raw_fd()) {
        println!("systemd doesn't keep the displays for us ({e}): a restart of mship-screen takes every picture away");
    }
    let _console = console();
    let start = Instant::now();
    let now = || start.elapsed().as_secs_f64();
    let text = again.then(|| std::fs::read_to_string(&state_file).ok()).flatten();
    let mut owner = Owner::new(displays, &panel.output, text.as_deref(), now());
    println!("{} the displays{}", if again { "still have" } else { "have" }, text.map_or("", |_| ", as they were"));
    let uevents = uevent::uevents().map_err(|e| format!("the kernel's events: {e}"))?;
    let listener = listen()?;
    fdstore::ready();

    let user = user().0;
    let (mut clients, mut next): (BTreeMap<Conn, Client>, Conn) = (BTreeMap::new(), 1);
    let (mut saved, mut alone, mut keys): (String, Instant, Option<Keys>) = (String::new(), Instant::now(), None);
    let mut followers: Vec<Conn> = vec![];
    loop {
        tell(&mut owner, &mut clients, &now);
        let text = owner.save();
        if text != saved {
            let new = state_file.with_extension("new");
            if let Err(e) = std::fs::write(&new, &text).and_then(|()| std::fs::rename(&new, &state_file)) {
                println!("{}: {e}", state_file.display());
            }
            saved = text;
        }

        followers.retain(|c| clients.contains_key(c));
        let host = followers.iter().any(|c| clients.get(c).is_some_and(|x| x.peer.root));
        if host {
            (alone, keys) = (Instant::now(), None);
        } else if keys.is_none() && alone.elapsed() >= ALONE {
            keys = Some(Keys::open());
        }
        let waits = [
            owner.due().map(|t| Duration::from_secs_f64((t - now()).max(0.0))),
            keys.as_ref().and_then(Keys::left),
            (!host && keys.is_none()).then(|| ALONE.saturating_sub(alone.elapsed())),
        ];
        // rounded up: not woken just before it is due
        let wait = waits.into_iter().flatten().min().map(|t| t + Duration::from_millis(1));
        let mut fds: Vec<RawFd> = vec![listener.as_raw_fd(), uevents.as_raw_fd()];
        fds.extend(clients.values().map(|c| c.line.stream.as_raw_fd()));
        fds.extend(keys.iter().flat_map(Keys::fds));
        let ready = uevent::poll(&fds, wait);

        if ready.contains(&uevents.as_raw_fd()) {
            let mut display = false;
            while let Some(u) = uevent::read_uevent(uevents.as_raw_fd()) {
                display |= u.split(|b| *b == 0).any(|f| f == b"SUBSYSTEM=drm");
            }
            if display {
                owner.plugged(now());
            }
        }
        while let Ok((s, _)) = listener.accept() {
            let Some((peer, pid)) = peer(&s, user).filter(|_| clients.len() < MOST) else { continue };
            if let Ok(line) = Line::new(s) {
                clients.insert(next, Client { line, peer, pid });
                next += 1;
            }
        }
        for c in clients.iter().filter(|(_, x)| ready.contains(&x.line.stream.as_raw_fd())).map(|(c, _)| *c).collect::<Vec<_>>() {
            let Some(x) = clients.get_mut(&c) else { continue };
            let peer = x.peer;
            let Ok(asks) = x.line.read::<Ask>() else {
                clients.remove(&c);
                owner.gone(c, now());
                continue;
            };
            for ask in asks {
                if ask == Ask::Follow {
                    followers.push(c);
                }
                let takes = matches!(ask, Ask::Picture { error: None });
                let fd = clients.get_mut(&c).filter(|_| takes).and_then(|x| x.line.fd());
                let dark = match &ask {
                    Ask::Power { output, on: false } if peer.root || peer.home => Some(output.clone()),
                    _ => None,
                };
                if let Some(output) = &dark {
                    owner.going_dark(output);
                    tell(&mut owner, &mut clients, &now);
                }
                // (mothershipd has the backlight itself)
                if dark.is_some() && !peer.root {
                    backlight::panel_off(|| owner.hear(c, ask, fd, peer, now()));
                } else {
                    owner.hear(c, ask, fd, peer, now());
                }
            }
        }
        for p in keys.as_mut().map(Keys::read).unwrap_or_default() {
            pressed(p, &mut owner, &mut clients, &panel.output, now());
        }
        let before = turn(&mut owner, &panel.output);
        owner.tick(now());
        if turn(&mut owner, &panel.output) != before {
            let_go(before);
        }
    }
}

/// Whose turn it is on the panel.
fn turn(owner: &mut Owner<Displays>, panel: &str) -> Option<String> {
    owner.state().output(panel).and_then(|o| o.front.clone())
}

/// The panel was taken from this VM without mothershipd's order: its input bridge has to let go of the touchscreen too.
fn let_go(vm: Option<String>) {
    let Some(vm) = vm.filter(|v| v != mship_screen::UI && !v.contains('/')) else { return };
    let ctl = PathBuf::from("/var/lib/mothership/vms").join(vm).join("input.ctl");
    if let Err(e) = std::os::unix::net::UnixDatagram::unbound().and_then(|s| s.set_nonblocking(true).and_then(|()| s.send_to(b"display off", &ctl))) {
        println!("{}: {e}", ctl.display());
    }
}

/// A key while mothershipd isn't there.
fn pressed(p: Press, owner: &mut Owner<Displays>, clients: &mut BTreeMap<Conn, Client>, panel: &str, now: f64) {
    let root = Peer { root: true, home: false };
    println!("{p:?} key");
    match p {
        // (an order of nobody's: its answer goes nowhere)
        Press::Home => {
            let_go(turn(owner, panel));
            owner.hear(0, Ask::Front { output: panel.into(), who: None }, None, root, now);
        }
        Press::Power => {
            let output = panel.to_string();
            if owner.pipes.lit(panel) {
                owner.going_dark(panel);
                tell(owner, clients, &|| now);
                backlight::panel_off(|| owner.hear(0, Ask::Power { output, on: false }, None, root, now));
            } else {
                backlight::panel_on(|| owner.hear(0, Ask::Power { output, on: true }, None, root, now));
            }
        }
    }
}
