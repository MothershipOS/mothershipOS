//! What mship-home is told on its command line.

use std::path::PathBuf;

use crate::backend::Options;

/// The user's theme on the phone: outside the images, kept over updates.
const THEME: &str = "/var/lib/mothership/config/theme.toml";

pub const HELP: &str = "mship-home [--sim[=<scene>]] [--theme <file>] [--size <width>x<height>] [--inset <px>]

  --sim[=<scene>]   simulated VMs instead of mothershipd: 0, 1, 3, 8 (so many), long, states, down, offline,
                    bare, slow, errors, many
  --theme <file>    the look (crates/mship-liquid/theme.toml says what there is); followed while it runs
  --size <w>x<h>    the window on a PC (432x864)
  --inset <px>      hidden at the top, a camera cutout (on a phone: its device.json)
  --start           for sway.conf: have systemd run it (mship-home.service), again after a crash

MSHIP_LOG=debug tells what it does, and how often it draws.";

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub sim: Option<String>,
    pub theme: Option<PathBuf>,
    pub size: Option<(u32, u32)>,
    pub inset: Option<u32>,
    /// the panel itself, without a compositor (only in a build with the feature `drm`)
    pub drm: bool,
    /// only have the service started (sway.conf)
    pub start: bool,
    pub help: bool,
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.into_iter();
    while let Some(x) = it.next() {
        let (name, mut value) = match x.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (x, None),
        };
        let mut need = |what: &str| value.take().or_else(|| it.next()).filter(|v| !v.is_empty()).ok_or(format!("{name} needs {what}"));
        match name.as_str() {
            "--sim" => a.sim = Some(value.take().unwrap_or_else(|| "3".into())),
            "--theme" => a.theme = Some(need("a file")?.into()),
            "--size" => {
                let v = need("a size, like 432x864")?;
                let size = v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                a.size = Some(size.filter(|(w, h)| (100..=8192).contains(w) && (100..=8192).contains(h)).ok_or(format!("{v} is no size: 432x864 would be one"))?);
            }
            "--inset" => {
                let v = need("a number of pixels")?;
                a.inset = Some(v.parse().ok().filter(|n| *n <= 1000).ok_or(format!("{v} is no number of pixels"))?);
            }
            "--drm" if cfg!(feature = "drm") => a.drm = true,
            "--start" => a.start = true,
            "--help" | "-h" => a.help = true,
            _ => return Err(format!("{name} is unknown (mship-home --help)")),
        }
        if value.is_some() {
            return Err(format!("{name} takes no value"));
        }
    }
    Ok(a)
}

pub fn options(a: &Args) -> Options {
    let phone = a.sim.is_none();
    let cutout = || mship_core::device::conf()["panel"]["top_inset"].as_u64().unwrap_or(0) as u32;
    Options {
        // a simulation on a PC shows the built-in look unless it is told another
        theme: a.theme.clone().or_else(|| phone.then(|| THEME.into())),
        size: a.size.unwrap_or((432, 864)),
        inset: a.inset.unwrap_or_else(|| if phone { cutout() } else { 0 }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Args, String> {
        parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn arguments_with_a_space_or_an_equals_sign() {
        assert_eq!(args(""), Ok(Args::default()));
        assert_eq!(args("--sim").unwrap().sim.as_deref(), Some("3"));
        let a = args("--sim=states --theme my.toml --size=360x720 --inset 60").unwrap();
        assert_eq!(a, Args { sim: Some("states".into()), theme: Some("my.toml".into()), size: Some((360, 720)), inset: Some(60), ..Args::default() });
        // what follows --sim is no scene
        assert!(args("--sim states").unwrap_err().starts_with("states is unknown"));
    }

    #[test]
    fn wrong_arguments_are_told_in_words() {
        assert_eq!(args("--size 432").unwrap_err(), "432 is no size: 432x864 would be one");
        assert_eq!(args("--size 0x0").unwrap_err(), "0x0 is no size: 432x864 would be one");
        assert_eq!(args("--inset -3").unwrap_err(), "-3 is no number of pixels");
        assert_eq!(args("--theme").unwrap_err(), "--theme needs a file");
        if !cfg!(feature = "drm") {
            assert_eq!(args("--drm").unwrap_err(), "--drm is unknown (mship-home --help)");
        }
        assert_eq!(args("--help=3").unwrap_err(), "--help takes no value");
    }

    #[test]
    fn the_phone_follows_the_users_theme_and_a_simulation_none() {
        assert_eq!(options(&args("").unwrap()).theme, Some(THEME.into()));
        let sim = options(&args("--sim").unwrap());
        assert_eq!((sim.theme, sim.inset, sim.size), (None, 0, (432, 864)));
        assert_eq!(options(&args("--sim --theme a.toml --inset 60").unwrap()).theme, Some("a.toml".into()));
    }
}
