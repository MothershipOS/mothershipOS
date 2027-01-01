//! `mship-home --start`, which sway.conf runs: the home screen as a service of systemd's (mship-home.service), that starts it
//! again after a crash; sway starts a program once. Only sway's programs are told where its sockets are, so that is written to a
//! file the service reads, and the file's appearing starts it (mship-home.path). It goes with sway's folder.

use std::path::Path;

/// In $XDG_RUNTIME_DIR; the two units name it.
const FILE: &str = "home.env";
const VARS: &[&str] = &["WAYLAND_DISPLAY", "SWAYSOCK"];
/// The way to the sound server, for what the home screen starts: where the image has one (mship-sway.service.d/audio.conf).
const SOUND: &[&str] = &["PIPEWIRE_RUNTIME_DIR", "PULSE_SERVER"];

pub fn start() -> Result<(), String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("--start is for sway's configuration: XDG_RUNTIME_DIR is not set")?;
    let text = lines(|v| std::env::var(v).ok())?;
    write(Path::new(&dir), &text).map_err(|e| format!("{}: {e}", Path::new(&dir).join(FILE).display()))
}

fn lines(get: impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::new();
    for v in VARS.iter().chain(SOUND) {
        match get(v).filter(|x| !x.is_empty() && !x.contains(['\n', '"', '\\'])) {
            Some(x) => out += &format!("{v}=\"{x}\"\n"),
            None if VARS.contains(v) => return Err(format!("--start is for sway's configuration: {v} is not set")),
            None => {}
        }
    }
    Ok(out)
}

fn write(dir: &Path, text: &str) -> std::io::Result<()> {
    // whole or not at all: the service starts the moment the name is there
    let new = dir.join(format!("{FILE}.new"));
    std::fs::write(&new, text)?;
    std::fs::rename(new, dir.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_is_told_where_sways_sockets_are() {
        let all = |v: &str| VARS.contains(&v).then(|| format!("/run/x/{v}"));
        assert!(lines(|v| Some(v.into())).unwrap().ends_with("PULSE_SERVER=\"PULSE_SERVER\"\n"));
        let text = lines(all).unwrap();
        assert_eq!(text, "WAYLAND_DISPLAY=\"/run/x/WAYLAND_DISPLAY\"\nSWAYSOCK=\"/run/x/SWAYSOCK\"\n");
        assert!(lines(|v| all(v).filter(|_| v != "SWAYSOCK")).unwrap_err().ends_with("SWAYSOCK is not set"));
        let dir = std::env::temp_dir().join(format!("mship-home-start-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write(&dir, &text).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), text);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_units_name_the_same_file() {
        let units = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dist/rootfs/etc/systemd/system");
        let read = |n: &str| std::fs::read_to_string(units.join(n)).unwrap();
        let file = format!("/run/mship-wayland/{FILE}\n");
        assert!(read("mship-home.path").contains(&format!("PathExists={file}")));
        let service = read("mship-home.service");
        assert!(service.contains(&format!("ConditionPathExists={file}")) && service.contains(&format!("EnvironmentFile={file}")));
        // only the switch in sway.conf may start it
        assert!(!service.contains("[Install]"));
    }
}
