//! mship-home: mothershipOS's home screen, in a window of its own (the phone's sway makes it the screen).

use std::process::ExitCode;

use mship_home::args;
use mship_home::backend::wayland;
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

fn main() -> ExitCode {
    let level = std::env::var("MSHIP_LOG").ok().and_then(|l| l.parse().ok()).unwrap_or(log::LevelFilter::Info);
    let _ = log::set_logger(&Stderr).map(|()| log::set_max_level(level));
    let a = match args::parse(std::env::args().skip(1)) {
        Ok(a) if a.help => {
            println!("{}", args::HELP);
            return ExitCode::SUCCESS;
        }
        Ok(a) if a.start => {
            return mship_home::service::start().map_or_else(
                |e| {
                    eprintln!("mship-home: {e}");
                    ExitCode::FAILURE
                },
                |()| ExitCode::SUCCESS,
            );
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
    #[cfg(feature = "drm")]
    let r = if a.drm { mship_home::backend::drm::run(daemon, &o) } else { wayland::run(daemon, &o) };
    #[cfg(not(feature = "drm"))]
    let r = wayland::run(daemon, &o);
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mship-home: {e}");
            ExitCode::FAILURE
        }
    }
}
