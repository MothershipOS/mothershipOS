//! mship-home: mothershipOS's home screen, on the phone's panel, or in a window on a PC.

use std::process::ExitCode;

use mship_home::args;
use mship_home::backend::{Options, drm};
use mship_home::broker::Broker;
use mship_home::daemon::Daemon;
use mship_home::sim::Sim;

/// The log: lines on stderr, the journal's on the phone.
struct Stderr;

impl log::Log for Stderr {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::max_level()
    }
    fn log(&self, r: &log::Record) {
        // other crates' debug lines are not ours to show
        if self.enabled(r.metadata()) && (r.level() <= log::Level::Warn || r.target().starts_with("mship")) {
            eprintln!("{}: {}", r.target().split("::").last().unwrap_or_default(), r.args());
        }
    }
    fn flush(&self) {}
}

/// In a window where there is a compositor for it, else on the panel.
#[cfg(feature = "window")]
fn show(daemon: Box<dyn Daemon>, o: &Options) -> Result<(), String> {
    use mship_home::backend::wayland;
    if std::env::var_os("WAYLAND_DISPLAY").is_some() { wayland::run(daemon, o) } else { drm::run(daemon, o) }
}

#[cfg(not(feature = "window"))]
fn show(daemon: Box<dyn Daemon>, o: &Options) -> Result<(), String> {
    drm::run(daemon, o)
}

fn main() -> ExitCode {
    let level = std::env::var("MSHIP_LOG").ok().and_then(|l| l.parse().ok()).unwrap_or(log::LevelFilter::Info);
    let _ = log::set_logger(&Stderr).map(|()| log::set_max_level(level));
    let a = match args::parse(std::env::args().skip(1)) {
        Ok(a) if a.help => {
            println!("{}", args::HELP);
            return ExitCode::SUCCESS;
        }
        Ok(a) => a,
        Err(e) => {
            eprintln!("mship-home: {e}");
            return ExitCode::from(2);
        }
    };
    let daemon: Box<dyn Daemon> = match &a.sim {
        Some(scene) => Box::new(Sim::new(scene)),
        None => Box::new(Broker::new(mship_core::api::SOCKET)),
    };
    let o = args::options(&a);
    let r = if a.panel { drm::run(daemon, &o) } else { show(daemon, &o) };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mship-home: {e}");
            ExitCode::FAILURE
        }
    }
}
