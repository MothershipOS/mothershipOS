//! `mship-shell --page <page>`: one part of the shell and nothing else, for the home screen mship-home. The page has the
//! usual back arrow; going back from it (also Escape, the swipe) closes the window. One process per session: a second
//! call hands its page over through a socket of our own (there is no session D-Bus) and ends. The process lives until
//! its window is closed and no terminal is open. `--page terminal` on its own opens no window.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use mship_core::api::Topic;
use mship_core::sway::Sway;

use crate::{OSK, S, settings, store, terminal, ui, vm};

/// The Wayland app_id of a page's window (sway.conf: a workspace of its own).
pub const APP_ID: &str = "mship-shell-page";
const SOCKET: &str = "mship-shell-page.sock";
const USAGE: &str = "usage: mship-shell [--page phone|store|store:<search>|vm:<id>|terminal]";

#[derive(Debug, Clone, PartialEq)]
pub enum Page {
    Phone,
    Store(String),
    Vm(String),
    Terminal,
}

impl Page {
    fn parse(s: &str) -> Result<Page, String> {
        match s.split_once(':') {
            None if s == "phone" => Ok(Page::Phone),
            None if s == "store" => Ok(Page::Store(String::new())),
            None if s == "terminal" => Ok(Page::Terminal),
            Some(("store", q)) => Ok(Page::Store(q.into())),
            // the id is a folder's name
            Some(("vm", d)) if !d.is_empty() && !d.starts_with('.') && !d.contains('/') => Ok(Page::Vm(d.into())),
            _ => Err(format!("there is no page \"{s}\"; {USAGE}")),
        }
    }

    /// The line the socket carries: what [`Page::parse`] reads.
    fn line(&self) -> String {
        let s = match self {
            Page::Phone => "phone".into(),
            Page::Store(q) if q.is_empty() => "store".into(),
            Page::Store(q) => format!("store:{}", q.replace(['\n', '\r'], " ")),
            Page::Vm(d) => format!("vm:{d}"),
            Page::Terminal => "terminal".into(),
        };
        s + "\n"
    }
}

/// The program's arguments (without its name): none is the whole shell.
pub fn args(args: impl IntoIterator<Item = String>) -> Result<Option<Page>, String> {
    let args: Vec<String> = args.into_iter().collect();
    match args.as_slice() {
        [] => Ok(None),
        [a, page] if a == "--page" => Page::parse(page).map(Some),
        [a] if a == "--page" => Err(format!("--page needs a page; {USAGE}")),
        _ => Err(format!("unknown argument \"{}\"; {USAGE}", args.join(" "))),
    }
}

/// A file in the runtime directory, locked for as long as it is kept.
fn lock(path: &Path, wait: bool) -> io::Result<Option<File>> {
    let f = File::options().create(true).truncate(false).write(true).open(path)?;
    let how = libc::LOCK_EX | if wait { 0 } else { libc::LOCK_NB };
    if unsafe { libc::flock(f.as_raw_fd(), how) } == 0 {
        return Ok(Some(f));
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::WouldBlock { Ok(None) } else { Err(e) }
}

/// Hand the page to the running process; false: there is none (nobody listens, or it is just ending).
fn send(socket: &Path, page: &Page) -> io::Result<bool> {
    let Ok(mut s) = UnixStream::connect(socket) else { return Ok(false) };
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    if s.write_all(page.line().as_bytes()).is_err() {
        return Ok(false);
    }
    let mut answer = String::new();
    match BufReader::new(s).read_line(&mut answer) {
        Ok(_) => Ok(answer == "ok\n"),
        Err(e) if e.kind() == io::ErrorKind::ConnectionReset => Ok(false),
        Err(e) => Err(io::Error::other(format!("the running mship-shell doesn't answer: {e}"))),
    }
}

/// The running process has the page now (None), or this one is it from here on: its socket.
fn claim(socket: &Path, page: &Page) -> io::Result<Option<UnixListener>> {
    // one at a time: two calls at once must not both take over
    let _turn = lock(&socket.with_extension("lock"), true)?;
    if send(socket, page)? {
        return Ok(None);
    }
    // what a dead process left
    let _ = std::fs::remove_file(socket);
    let l = UnixListener::bind(socket)?;
    l.set_nonblocking(true)?;
    Ok(Some(l))
}

pub fn run(page: Page) -> glib::ExitCode {
    let done = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set: this runs inside the sway session"))
        .and_then(|d| if page == Page::Terminal { only_terminal(&PathBuf::from(d)).map(|()| glib::ExitCode::SUCCESS) } else { pages(&PathBuf::from(d), page) });
    done.unwrap_or_else(|e| {
        eprintln!("mship-shell: {e}");
        glib::ExitCode::FAILURE
    })
}

/// A terminal without any GTK.
fn only_terminal(dir: &Path) -> io::Result<()> {
    if send(&dir.join(SOCKET), &Page::Terminal)? {
        return Ok(());
    }
    // another one already waits for the terminals to close: only show them
    let Some(_watching) = lock(&dir.join("mship-shell-terminal.lock"), false)? else {
        terminal::open();
        return Ok(());
    };
    terminal::run(OSK)
}

struct Instance {
    app: adw::Application,
    sh: S,
    /// an empty page under the one asked for: it gives that one its back arrow, and showing it is closing
    root: adw::NavigationPage,
    /// not shown yet: mothershipd's state is on its way
    wanted: RefCell<Option<Page>>,
    /// the stack is being changed: the empty page coming up means nothing
    switching: Cell<bool>,
    /// it is ending: no more pages are taken
    ending: Cell<bool>,
}

thread_local! {
    static INSTANCE: RefCell<Option<Rc<Instance>>> = const { RefCell::new(None) };
}

fn instance() -> Option<Rc<Instance>> {
    INSTANCE.with_borrow(Clone::clone)
}

fn pages(dir: &Path, page: Page) -> io::Result<glib::ExitCode> {
    let Some(listener) = claim(&dir.join(SOCKET), &page)? else { return Ok(glib::ExitCode::SUCCESS) };
    // GTK's app_id on Wayland is the program's name
    glib::set_prgname(Some(APP_ID));
    // without an application id (GTK would take that one as app_id), so the icons' place has to be said
    let app = adw::Application::builder().resource_base_path("/os/mothership/Shell").flags(gio::ApplicationFlags::NON_UNIQUE).build();
    let first = RefCell::new(Some((listener, page)));
    app.connect_activate(move |app| {
        if let Some((listener, page)) = first.take() {
            start(app, listener, page);
        }
    });
    // the arguments are ours, not GTK's
    Ok(app.run_with_args::<&str>(&[]))
}

fn start(app: &adw::Application, listener: UnixListener, page: Page) {
    let sh = crate::new_shell(app, &[Topic::Power, Topic::Vms, Topic::Handover, Topic::Host, Topic::Handles]);
    let root = adw::NavigationPage::new(&gtk::Box::new(gtk::Orientation::Vertical, 0), "Back");
    sh.nav.add(&root);
    let i = Rc::new(Instance { app: app.clone(), sh, root, wanted: RefCell::new(Some(page)), switching: Cell::new(false), ending: Cell::new(false) });
    INSTANCE.set(Some(i.clone()));

    i.sh.nav.connect_visible_page_notify(|_| {
        let Some(i) = instance() else { return };
        if !i.switching.get() && i.sh.visible_page().as_ref() == Some(&i.root) {
            // off the screen at once, so the empty page isn't seen; the rest when the view is done popping
            i.sh.win.set_visible(false);
            glib::idle_add_local_once(close);
        }
    });
    i.sh.win.connect_close_request(|_| {
        close();
        glib::Propagation::Stop
    });
    // Escape also while nothing has the focus (else the view takes it itself)
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(|_, key, _, _| match instance() {
        Some(i) if key == gdk::Key::Escape && i.sh.win.visible_dialog().is_none() => {
            i.sh.pop();
            glib::Propagation::Stop
        }
        _ => glib::Propagation::Proceed,
    });
    i.sh.win.add_controller(keys);

    terminal::watch_page(OSK, || {
        glib::idle_add_once(|| {
            if instance().is_some_and(|i| i.sh.hidden.get()) {
                end();
            }
        });
    });
    let fd = listener.as_raw_fd();
    glib::source::unix_fd_add_local(fd, glib::IOCondition::IN, move |_, _| {
        if let Ok((s, _)) = listener.accept() {
            serve(s);
        }
        glib::ControlFlow::Continue
    });

    // the page is built once mothershipd's VMs are here (at most half a second): it asks it things right away
    let mut left = 25;
    glib::timeout_add_local(Duration::from_millis(20), move || {
        left -= 1;
        if left > 0 && i.sh.broker.state(Topic::Vms).is_none() {
            return glib::ControlFlow::Continue;
        }
        if let Some(page) = i.wanted.take() {
            show(&i, page);
        }
        glib::ControlFlow::Break
    });
}

/// A later call's page.
fn serve(mut s: UnixStream) {
    let Some(i) = instance().filter(|i| !i.ending.get()) else { return };
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let mut line = String::new();
    if BufReader::new(&s).read_line(&mut line).is_err() {
        return;
    }
    let Ok(page) = Page::parse(line.trim_end_matches('\n')) else { return };
    let _ = s.write_all(b"ok\n");
    if page == Page::Terminal {
        terminal::open();
    } else if i.wanted.borrow().is_some() {
        i.wanted.replace(Some(page));
    } else {
        show(&i, page);
    }
}

/// Every page and dialog away (their timers and listeners stop with them).
fn clear(i: &Instance) {
    for _ in 0..4 {
        if let Some(d) = i.sh.win.visible_dialog() {
            d.force_close();
        }
    }
    i.sh.nav.pop_to_page(&i.root);
}

/// This page alone, in front.
fn show(i: &Instance, page: Page) {
    i.sh.hidden.set(false);
    i.sh.look();
    i.switching.set(true);
    i.sh.nav.set_animate_transitions(false);
    clear(i);
    match page {
        Page::Phone => i.sh.push(&settings::phone_page(&i.sh)),
        Page::Store(q) => i.sh.push(&store::store_page_query(&i.sh, &q)),
        Page::Vm(d) => i.sh.push(&vm::vm_page(&i.sh, &d)),
        // never a window's page
        Page::Terminal => {}
    }
    i.sh.nav.set_animate_transitions(true);
    i.switching.set(false);
    i.sh.win.present();
    // nothing focused until it is tapped, else the keyboard covers the page
    gtk::prelude::GtkWindowExt::set_focus(&i.sh.win, None::<&gtk::Widget>);
    // a window that was there already: sway brings it up (a new one: its for_window line)
    if let Ok(mut s) = Sway::session() {
        let _ = s.command(&format!("[app_id=\"^{APP_ID}$\"] focus"));
    }
}

/// The window is closed: back to the home screen, and the end unless a terminal is still open.
fn close() {
    let Some(i) = instance() else { return };
    // already done
    if i.sh.hidden.replace(true) {
        return;
    }
    let typing = gtk::prelude::GtkWindowExt::focus(&i.sh.win).is_some_and(|w| w.is::<gtk::Text>() || w.is::<gtk::TextView>());
    i.switching.set(true);
    i.sh.win.set_visible(false);
    clear(&i);
    i.switching.set(false);
    if typing {
        ui::signal_named(OSK, libc::SIGUSR1);
    }
    if let Ok(mut s) = Sway::session() {
        let _ = s.command("workspace number 1");
    }
    i.sh.look();
    if !terminal::is_open() {
        end();
    }
}

fn end() {
    if let Some(i) = instance() {
        i.ending.set(true);
        i.app.quit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(a: &[&str]) -> Result<Option<Page>, String> {
        args(a.iter().map(|s| s.to_string()))
    }

    #[test]
    fn no_arguments_are_the_whole_shell() {
        assert_eq!(run(&[]), Ok(None));
    }

    #[test]
    fn every_page_is_named() {
        assert_eq!(run(&["--page", "phone"]), Ok(Some(Page::Phone)));
        assert_eq!(run(&["--page", "store"]), Ok(Some(Page::Store(String::new()))));
        assert_eq!(run(&["--page", "store:ubuntu: touch"]), Ok(Some(Page::Store("ubuntu: touch".into()))));
        assert_eq!(run(&["--page", "vm:pixelos"]), Ok(Some(Page::Vm("pixelos".into()))));
        assert_eq!(run(&["--page", "terminal"]), Ok(Some(Page::Terminal)));
    }

    #[test]
    fn what_isnt_a_page_is_refused() {
        for a in [&["--page"][..], &["--page", "wifi"], &["--page", "vm:"], &["--page", "vm:../x"], &["--page", "phone:x"], &["phone"], &["--page", "phone", "x"]] {
            assert!(run(a).is_err(), "{a:?}");
        }
    }

    #[test]
    fn the_socket_line_says_the_same_page() {
        for p in [Page::Phone, Page::Store(String::new()), Page::Store("a b".into()), Page::Vm("x".into()), Page::Terminal] {
            let line = p.line();
            assert_eq!(Page::parse(line.strip_suffix('\n').unwrap()), Ok(p));
        }
        assert_eq!(Page::Store("a\nb".into()).line(), "store:a b\n");
    }

    #[test]
    fn a_second_call_hands_its_page_over_and_a_dead_ones_socket_is_taken() {
        let dir = std::env::temp_dir().join(format!("mship-shell-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join(SOCKET);
        let first = claim(&socket, &Page::Phone).unwrap().expect("nobody there yet");
        first.set_nonblocking(false).unwrap();
        let there = std::thread::spawn(move || {
            let (mut s, _) = first.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&s).read_line(&mut line).unwrap();
            s.write_all(b"ok\n").unwrap();
            line
        });
        assert!(claim(&socket, &Page::Vm("x".into())).unwrap().is_none());
        assert_eq!(there.join().unwrap(), "vm:x\n");
        // its listener is gone now, the file isn't
        assert!(socket.exists());
        assert!(claim(&socket, &Page::Phone).unwrap().is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
