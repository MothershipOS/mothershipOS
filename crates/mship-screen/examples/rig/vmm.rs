//! What stands in for crosvm: a Wayland client of mship-presenter that shows one colour and draws it again after each frame
//! callback, and crosvm's control socket as far as mothershipd and the launcher ask it. Each frame is a buffer of its own in
//! memory the GPU can share (udmabuf), so it goes the way a guest's pictures go.

use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use wayland_client::protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

/// what the VM shows
const COLOUR: u32 = 0xffff4020;
static ADDED: AtomicBool = AtomicBool::new(false);

pub fn main(args: &[String]) {
    let after = |k: &str| args.iter().position(|a| a == k).map(|i| PathBuf::from(&args[i + 1]));
    // `crosvm gpu add-displays ... <socket>`: the launcher gives the guest a display
    if args[0] == "gpu" {
        let r = mship_core::crosvm::request(Path::new(args.last().unwrap()), &args[1].clone().into(), std::time::Duration::from_secs(2));
        std::process::exit(r.is_err() as i32);
    }
    let (socket, display) = (after("--socket").unwrap(), after("--wayland-sock").unwrap());
    std::env::set_current_dir(socket.parent().unwrap()).unwrap();
    std::thread::spawn(move || control(&socket));
    while !ADDED.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    show(&display);
}

/// One packet a connection: every request is answered well, two end us.
fn control(path: &Path) {
    let p = path.as_os_str().as_bytes();
    // SAFETY: plain socket calls with buffers that outlive them
    unsafe {
        let mut sa: libc::sockaddr_un = std::mem::zeroed();
        sa.sun_family = libc::AF_UNIX as libc::sa_family_t;
        sa.sun_path.iter_mut().zip(p).for_each(|(to, from)| *to = *from as libc::c_char);
        let l = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0);
        assert_eq!(libc::bind(l, (&sa as *const libc::sockaddr_un).cast(), size_of_val(&sa) as u32), 0);
        assert_eq!(libc::listen(l, 8), 0);
        loop {
            let c = OwnedFd::from_raw_fd(libc::accept(l, std::ptr::null_mut(), std::ptr::null_mut()));
            let mut b = [0u8; 4096];
            let n = libc::recv(c.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), 0).max(0) as usize;
            let asked = String::from_utf8_lossy(&b[..n]).into_owned();
            ADDED.fetch_or(asked.contains("add-displays"), Ordering::SeqCst);
            let ok: &[u8] = if asked.contains("Stats") {
                br#"{"BalloonStats":{"stats":{"available_memory":100000000,"total_memory":200000000},"balloon_actual":0}}"#
            } else {
                b"\"Ok\""
            };
            libc::send(c.as_raw_fd(), ok.as_ptr().cast(), ok.len(), libc::MSG_NOSIGNAL);
            if asked.contains("Powerbtn") || asked.contains("Exit") {
                std::process::exit(0);
            }
        }
    }
}

#[derive(Default)]
struct Guest {
    compositor: Option<wl_compositor::WlCompositor>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    surface: Option<wl_surface::WlSurface>,
    size: (i32, i32),
    /// (buffer, the presenter has it)
    buffers: Vec<(wl_buffer::WlBuffer, bool)>,
    ready: bool,
    frames: u64,
}

fn show(display: &Path) {
    let conn = Connection::from_socket(std::os::unix::net::UnixStream::connect(display).unwrap()).unwrap();
    let mut q = conn.new_event_queue();
    let h = q.handle();
    conn.display().get_registry(&h, ());
    let mut g = Guest::default();
    q.roundtrip(&mut g).unwrap();
    let surface = g.compositor.as_ref().unwrap().create_surface(&h, ());
    let xdg = g.shell.as_ref().unwrap().get_xdg_surface(&surface, &h, ());
    let top = xdg.get_toplevel(&h, ());
    top.set_title("crosvm".into());
    surface.commit();
    g.surface = Some(surface);
    while let Ok(_) = q.blocking_dispatch(&mut g) {
        if g.ready && g.buffers.is_empty() {
            for _ in 0..3 {
                let b = g.buffer(&h);
                g.buffers.push((b, false));
            }
            g.draw(&h);
        }
    }
}

impl Guest {
    fn buffer(&self, h: &QueueHandle<Guest>) -> wl_buffer::WlBuffer {
        let (w, height) = self.size;
        let len = (w * 4 * height) as usize;
        let size = len.next_multiple_of(4096);
        // SAFETY: a new memory file, and the kernel's struct udmabuf_create
        let fd = unsafe {
            let m = OwnedFd::from_raw_fd(libc::memfd_create(c"frame".as_ptr(), libc::MFD_ALLOW_SEALING | libc::MFD_CLOEXEC));
            let mut f = std::fs::File::from(m.try_clone().unwrap());
            f.write_all(&COLOUR.to_ne_bytes().repeat(size / 4)).unwrap();
            assert_eq!(libc::fcntl(m.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK), 0);
            let dev = std::fs::File::options().read(true).write(true).open("/dev/udmabuf").expect("udmabuf");
            let create = [m.as_raw_fd() as u64 | 1 << 32, 0, size as u64];
            let fd = libc::ioctl(dev.as_raw_fd(), 0x40187542, create.as_ptr());
            assert!(fd >= 0, "udmabuf: {}", std::io::Error::last_os_error());
            OwnedFd::from_raw_fd(fd)
        };
        let p = self.dmabuf.as_ref().unwrap().create_params(h, ());
        p.add(fd.as_fd(), 0, 0, (w * 4) as u32, 0, 0);
        // XR24
        p.create_immed(w, height, 0x34325258, zwp_linux_buffer_params_v1::Flags::empty(), h, ())
    }

    fn draw(&mut self, h: &QueueHandle<Guest>) {
        let Some((b, busy)) = self.buffers.iter_mut().find(|(_, busy)| !busy) else { return println!("no buffer came back") };
        *busy = true;
        let s = self.surface.as_ref().unwrap();
        s.attach(Some(b), 0, 0);
        s.damage(0, 0, i32::MAX, i32::MAX);
        s.frame(h, ());
        s.commit();
        self.frames += 1;
        let _ = std::fs::write("frames", self.frames.to_string());
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Guest {
    fn event(g: &mut Self, r: &wl_registry::WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, h: &QueueHandle<Self>) {
        let wl_registry::Event::Global { name, interface, .. } = e else { return };
        match interface.as_str() {
            "wl_compositor" => g.compositor = Some(r.bind(name, 4, h, ())),
            "xdg_wm_base" => g.shell = Some(r.bind(name, 1, h, ())),
            "zwp_linux_dmabuf_v1" => g.dmabuf = Some(r.bind(name, 3, h, ())),
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Guest {
    fn event(_: &mut Self, s: &xdg_wm_base::XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            s.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Guest {
    fn event(g: &mut Self, s: &xdg_surface::XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = e {
            s.ack_configure(serial);
            g.ready = g.size.0 > 0;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Guest {
    fn event(g: &mut Self, _: &xdg_toplevel::XdgToplevel, e: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = e
            && g.size.0 == 0
        {
            g.size = (width, height);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Guest {
    fn event(g: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, _: &(), _: &Connection, h: &QueueHandle<Self>) {
        g.draw(h);
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for Guest {
    fn event(g: &mut Self, b: &wl_buffer::WlBuffer, e: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = e {
            g.buffers.iter_mut().filter(|(x, _)| x.id() == b.id()).for_each(|x| x.1 = false);
        }
    }
}

wayland_client::delegate_noop!(Guest: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(Guest: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(Guest: ignore zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1);
wayland_client::delegate_noop!(Guest: ignore zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1);
