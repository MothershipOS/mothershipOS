//! `install [folder] | --back`: a phone's images (what `./build` made) onto the running phone, and the set before them back.
//! `deploy <boot image>`: only the boot image. The work is done on the phone by phone/install.sh.
//!
//! A phone that boots its own Android boot image (port.json boot.boots "el2") has no way back from here when that image
//! doesn't start (Xiaomi's EDL is closed): its boot partition is only written with an image whose kernel already runs, from
//! `fastboot boot`. The kernel says which build it is in /proc/version: `mship-<stamp>@`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use crate::link;

fn top() -> PathBuf {
    crate::repo().join("mothershipOS")
}

fn script() -> PathBuf {
    top().join("crates/mship-dev/phone/install.sh")
}

struct Port {
    partition: String,
    boots: String,
}

fn port() -> Result<Port> {
    let boot = &crate::port_json("port.json")["boot"];
    let get = |k: &str| boot[k].as_str().map(String::from).with_context(|| format!("{}: port.json has no boot.{k}", crate::port_name()));
    Ok(Port { partition: get("partition")?, boots: get("boots")? })
}

/// The build a kernel is of: "Linux version 7.3.11 (mship-0123456789ab@mothership-build) ..."
pub fn stamp_of(version: &str) -> Option<&str> {
    version.split_once("(mship-")?.1.split_once('@').map(|(s, _)| s)
}

/// Whether this boot image may be written: `running` is /proc/version
fn started(boots: &str, stamp: &str, running: &str, image: &Path) -> Result<()> {
    ensure!(boots != "el2" || stamp_of(running) == Some(stamp),
        "this boot image (build {stamp}) hasn't started on the phone, which runs {}: from the bootloader, fastboot boot {}, then this again",
        stamp_of(running).map_or("another kernel".into(), |s| format!("build {s}")), image.display());
    Ok(())
}

fn text(v: &Value) -> Result<&str> {
    v.as_str().context("not a description ./build writes")
}

/// flash.json of a folder: the three files with their sums, and the boot image's build
fn read_set(dir: &Path) -> Result<([(PathBuf, String); 3], String)> {
    let f = dir.join("flash.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).with_context(|| format!("{}: not a folder ./build made", dir.display()))?)?;
    ensure!(v["machine"] == crate::port_name().as_str(), "{}: images for {}, not {} (MSHIP_PORT)", dir.display(), v["machine"], crate::port_name());
    let one = |k: &str| -> Result<(PathBuf, String)> {
        let i = &v["images"][k];
        let (p, want) = (dir.join(text(&i["file"])?), text(&i["sha256"])?);
        ensure!(link::sha256(&p)? == want, "{}: not the file flash.json describes", p.display());
        Ok((p, want.into()))
    };
    let stamp = text(&v["stamps"]["boot"]).context("these images are from before the layout all phones share: build them again")?;
    Ok(([one("boot")?, one("system")?, one("port")?], stamp.into()))
}

fn run(files: &[(&str, &Path)], reboot: bool, args: &[&str]) -> Result<()> {
    println!("{}", link::script(&script(), files, if reboot { "REBOOT=1" } else { "" }, args, 3600)?);
    Ok(())
}

pub fn install(dir: Option<PathBuf>, reboot: bool) -> Result<()> {
    let p = port()?;
    let dir = dir.unwrap_or_else(|| top().join("out").join(format!("{}-{}", crate::port_name(), p.boots)));
    let ([boot, system, port_image], stamp) = read_set(&dir)?;
    link::right_phone()?;
    started(&p.boots, &stamp, &link::sh("cat /proc/version", 10)?, &boot.0)?;
    run(&[("boot", &boot.0), ("system.erofs", &system.0), ("port.erofs", &port_image.0)], reboot,
        &["images", "{url}", &p.partition, &boot.1, &system.1, &port_image.1])
}

pub fn back(reboot: bool) -> Result<()> {
    let p = port()?;
    link::right_phone()?;
    run(&[], reboot, &["back", &p.partition])
}

pub fn deploy(image: &Path, reboot: bool) -> Result<()> {
    let p = port()?;
    // beside the image: <image>.json (mship-boot-image), or the whole set's flash.json
    let own = PathBuf::from(format!("{}.json", image.display()));
    let (sum, stamp) = if own.is_file() {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&own)?)?;
        ensure!(v["machine"] == crate::port_name().as_str(), "{}: for {}, not {} (MSHIP_PORT)", image.display(), v["machine"], crate::port_name());
        (text(&v["sha256"])?.to_string(), text(&v["stamp"])?.to_string())
    } else if let Some(d) = image.parent().filter(|d| d.join("flash.json").is_file()) {
        let ([boot, ..], stamp) = read_set(d)?;
        ensure!(boot.0.file_name() == image.file_name(), "{}: not the boot image of its folder", image.display());
        (boot.1, stamp)
    } else {
        bail!("{}: neither {} nor a flash.json says what it is; ./build <target> mship-boot-image makes both", image.display(), own.display());
    };
    ensure!(link::sha256(image)? == sum, "{}: not the file its description is of", image.display());
    link::right_phone()?;
    started(&p.boots, &stamp, &link::sh("cat /proc/version", 10)?, image)?;
    run(&[("boot", image)], reboot, &["boot", "{url}", &p.partition, &sum])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Output};

    #[test]
    fn a_boot_image_has_to_have_started() {
        let v = "Linux version 7.3.11 (mship-0123456789ab@mothership-build) (aarch64-mship-linux-gcc) #1";
        let i = Path::new("boot.img");
        assert_eq!(stamp_of(v), Some("0123456789ab"));
        assert!(started("el2", "0123456789ab", v, i).is_ok());
        assert!(started("el2", "ffffffffffff", v, i).unwrap_err().to_string().contains("fastboot boot boot.img"));
        assert!(started("el2", "0123456789ab", "Linux version 7.3.11 (u@h)", i).is_err());
        assert!(started("uboot", "ffffffffffff", v, i).is_ok(), "EDL is open there");
    }

    /// phone/install.sh against a folder and a file in the place of the partitions
    struct Phone {
        d: tempfile::TempDir,
        shell: &'static [&'static str],
    }

    impl Phone {
        fn new(shell: &'static [&'static str]) -> Self {
            let p = Phone { d: tempfile::tempdir().unwrap(), shell };
            std::fs::create_dir_all(p.at("data")).unwrap();
            p.put("boot_b", &format!("{:<8192}", "old boot"));
            p
        }
        fn at(&self, f: &str) -> PathBuf {
            self.d.path().join(f)
        }
        fn put(&self, f: &str, text: &str) {
            std::fs::create_dir_all(self.at(f).parent().unwrap()).unwrap();
            std::fs::write(self.at(f), text).unwrap();
        }
        /// the start of a file; "": it isn't there
        fn is(&self, f: &str) -> String {
            std::fs::read_to_string(self.at(f)).unwrap_or_default().trim_end().chars().take(8).collect()
        }
        fn script(&self, args: &[&str]) -> Output {
            Command::new(self.shell[0]).args(&self.shell[1..]).arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("phone/install.sh")).args(args)
                .env("DATA", self.at("data")).env("BOOT", self.at("boot_b")).env_remove("REBOOT").output().unwrap()
        }
        /// the images `n`, over HTTP; `spoil`: this file's sum is wrong
        fn install(&self, n: &str, spoil: &str) -> Output {
            let names = ["boot", "system.erofs", "port.erofs"];
            let mut files = vec![];
            let mut sums = vec![];
            for f in names {
                self.put(&format!("pc/{f}"), &format!("{n} {f}"));
                files.push((f.to_string(), self.at(&format!("pc/{f}"))));
                sums.push(if f == spoil { "0".into() } else { link::sha256(&self.at(&format!("pc/{f}"))).unwrap() });
            }
            let url = link::serve_at("127.0.0.1", files).unwrap();
            self.script(&["images", &url, "boot_b", &sums[0], &sums[1], &sums[2]])
        }
    }

    fn ok(o: Output) -> String {
        let t = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success(), "{t}");
        t
    }

    fn fails(o: Output, why: &str) {
        let t = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(!o.status.success() && t.contains(why), "{t}");
    }

    const SHELLS: [&[&str]; 2] = [&["sh"], &["busybox", "sh"]];
    const I: &str = "data/mship-images";

    #[test]
    fn images_go_on_and_back() {
        for shell in SHELLS {
            let p = Phone::new(shell);
            let s = |set: &str| p.is(&format!("{I}/{set}/system.erofs"));
            fails(p.script(&["back", "boot_b"]), "no boot image from before");
            fails(p.script(&["boot", "http://127.0.0.1:1", "boot_b", "0"]), "no images");
            // images from before there were sets: kept as the ones before
            p.put(&format!("{I}/system.erofs"), "flat sys");
            p.put(&format!("{I}/port.erofs"), "flat port");
            fails(p.install("v1", "port.erofs"), "didn't arrive whole");
            assert_eq!((s("current"), p.is("boot_b")), ("".into(), "old boot".into()), "nothing changed");
            assert!(ok(p.install("v1", "")).contains("INSTALLED"));
            assert_eq!((s("current"), s("previous")), ("v1 syste".into(), "flat sys".into()));
            assert!(p.is("boot_b").starts_with("v1 boot"));
            assert!(!p.at(I).join("system.erofs").exists() && p.is(&format!("{I}/boot.old")) == "old boot");
            ok(p.install("v2", ""));
            assert_eq!((s("current"), s("previous")), ("v2 syste".into(), "v1 syste".into()));
            // back, and forth again
            assert!(ok(p.script(&["back", "boot_b"])).contains("BACK"));
            assert_eq!((s("current"), s("previous")), ("v1 syste".into(), "v2 syste".into()));
            assert!(p.is("boot_b").starts_with("v1 boot") && p.at(I).join("system.erofs").exists());
            ok(p.script(&["back", "boot_b"]));
            assert!(s("current") == "v2 syste" && p.is("boot_b").starts_with("v2 boot"));
        }
    }

    #[test]
    fn what_stops_an_install() {
        let p = Phone::new(SHELLS[0]);
        p.put("data/vms/a/vm.json", "{}");
        fails(p.install("v1", ""), "aren't in the partition's folder");
        // the link of a phone that isn't moved yet: it installs, and goes back with the boot image alone
        std::os::unix::fs::symlink(".", p.at("data/mothership")).unwrap();
        ok(p.install("v1", ""));
        ok(p.script(&["back", "boot_b"]));
        assert_eq!((p.is("boot_b"), p.is(&format!("{I}/current/system.erofs"))), ("old boot".into(), "v1 syste".into()));
        // moved for good: the old root wouldn't find its VMs
        std::fs::remove_file(p.at("data/mothership")).unwrap();
        std::fs::create_dir(p.at("data/mothership")).unwrap();
        fails(p.script(&["back", "boot_b"]), "no images from before");
        // too large for its partition: the one there stays
        p.put("boot_b", "small");
        fails(p.install("v2", ""), "larger than its partition");
        assert_eq!(p.is("boot_b"), "small");
    }
}
