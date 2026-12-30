//! Files to and from the phone over the dev link: `push`, `pull`, and what `install` and `handles` send. The phone fetches
//! over HTTP from this PC (10.42.0.1) and sends with nc; its busybox is there in the images and in the RAM host.

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use sha2::Digest;

use crate::shell;

const PC: &str = "10.42.0.1";

/// `text` as one word of the phone's shell
pub fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

pub fn sha256(p: &Path) -> Result<String> {
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(p).with_context(|| p.display().to_string())?, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The phone's answer to a command that has to succeed
pub fn sh(cmd: &str, secs: u64) -> Result<String> {
    let (out, rc) = shell::run(cmd, Duration::from_secs(secs))?;
    ensure!(rc == Some(0), "on the phone: {}", if out.is_empty() { "no answer" } else { &out });
    Ok(out)
}

/// The phones share an address: only the one MSHIP_PORT names.
pub fn right_phone() -> Result<()> {
    let is = sh("tr '\\0' ' ' < /proc/device-tree/compatible; echo", 10)?;
    ensure!(is.split_whitespace().any(|c| c.split_once(',').is_some_and(|(_, d)| d == crate::port_name())),
        "the phone on the dev link is {}, not {} (MSHIP_PORT)", is.trim(), crate::port_name());
    Ok(())
}

/// What `mship-dev try` laid over the images' programs
pub fn tried() -> Result<Vec<String>> {
    let m = sh("cut -d' ' -f5 /proc/self/mountinfo", 10)?;
    Ok(m.lines().map(str::trim).filter(|p| (p.starts_with("/usr/") || p.starts_with("/opt/")) && *p != "/usr/lib/modules").map(String::from).collect())
}

fn answer(mut c: TcpStream, files: &[(String, PathBuf)]) -> std::io::Result<()> {
    let mut line = String::new();
    let mut r = std::io::BufReader::new(c.try_clone()?);
    r.read_line(&mut line)?;
    let mut header = String::new();
    while r.read_line(&mut header)? > 2 {
        header.clear();
    }
    let name = line.split(' ').nth(1).unwrap_or_default().trim_start_matches('/');
    let Some((_, p)) = files.iter().find(|(n, _)| n == name) else { return c.write_all(b"HTTP/1.0 404 Not Found\r\n\r\n") };
    let mut f = std::fs::File::open(p)?;
    c.write_all(format!("HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n", f.metadata()?.len()).as_bytes())?;
    std::io::copy(&mut f, &mut c).map(|_| ())
}

pub fn serve_at(addr: &str, files: Vec<(String, PathBuf)>) -> Result<String> {
    let l = TcpListener::bind((addr, 0)).with_context(|| format!("the dev link ({addr}) is not up"))?;
    let url = format!("http://{addr}:{}", l.local_addr()?.port());
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let _ = answer(c, &files);
        }
    });
    Ok(url)
}

/// Serve files under these names while this program runs; the address they are at.
pub fn serve(files: &[(&str, &Path)]) -> Result<String> {
    serve_at(PC, files.iter().map(|(n, p)| (n.to_string(), p.to_path_buf())).collect())
}

/// Send a script and run it: `sh script args`. `more`: files it fetches from the address in its `{url}` argument
pub fn script(script: &Path, more: &[(&str, &Path)], env: &str, args: &[&str], secs: u64) -> Result<String> {
    let mut files = more.to_vec();
    files.push(("script", script));
    let url = serve(&files)?;
    let args: Vec<String> = args.iter().map(|a| quoted(&a.replace("{url}", &url))).collect();
    sh(&format!("S=$(mktemp) && busybox wget -q -O $S {url}/script && {env} sh $S {}; R=$?; rm -f $S; [ $R = 0 ]", args.join(" ")), secs)
}

pub fn push(file: &Path, to: &str) -> Result<()> {
    let (sum, url) = (sha256(file)?, serve(&[("file", file)])?);
    let exec = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(file)?.permissions()) & 0o111 != 0;
    let (to, new) = (quoted(to), quoted(&format!("{to}.new")));
    sh(&format!("busybox wget -q -O {new} {url}/file && [ \"$(sha256sum {new} | cut -d' ' -f1)\" = {sum} ] && chmod {} {new} && mv {new} {to}",
        if exec { "755" } else { "644" }), 1800)?;
    Ok(())
}

pub fn pull(from: &str, file: &Path) -> Result<()> {
    let l = TcpListener::bind((PC, 0)).with_context(|| format!("the dev link ({PC}) is not up"))?;
    let port = l.local_addr()?.port();
    let part = file.with_extension("part");
    let out = std::fs::File::create(&part).with_context(|| part.display().to_string())?;
    let got = std::thread::spawn(move || -> std::io::Result<()> {
        let (mut c, _) = l.accept()?;
        let mut b = std::io::BufWriter::new(out);
        let mut buf = vec![0; 1 << 16];
        loop {
            match c.read(&mut buf)? {
                0 => return b.flush(),
                n => b.write_all(&buf[..n])?,
            }
        }
    });
    let from = quoted(from);
    // the sum first: when the file isn't there nothing is sent, and nobody waits
    let sum = sh(&format!("sha256sum {from} | cut -d' ' -f1 | grep . && busybox nc {PC} {port} < {from}"), 1800)?;
    got.join().map_err(|_| anyhow::anyhow!("receiving failed"))??;
    ensure!(sha256(&part)? == sum.trim(), "{from} didn't arrive whole");
    std::fs::rename(&part, file)?;
    Ok(())
}

/// `try`: a program from this PC over the images' one, until the phone restarts. `off`: the images' own again
pub fn try_program(file: &Path, off: bool) -> Result<()> {
    let name = file.file_name().context("which program?")?.to_string_lossy().into_owned();
    let at = sh(&format!("command -v {}", quoted(&name)), 10).with_context(|| format!("{name}: the images have no such program"))?;
    let at = at.trim();
    ensure!(at.starts_with("/usr/"), "{name}: {at:?} is no program of the images");
    if tried()?.iter().any(|p| p == at) {
        sh(&format!("umount -l {at}"), 10)?;
    }
    if !off {
        sh("mkdir -p /run/mothership-try", 10)?;
        let new = format!("/run/mothership-try/{name}");
        push(file, &new)?;
        sh(&format!("chmod 755 {new} && mount --bind {new} {at}"), 10)?;
    }
    // what starts it
    let units = sh(&format!("grep -lE '^ExecStart=[-+!@:]*{at}( |$)' /usr/lib/systemd/system/*.service /etc/systemd/system/*.service 2>/dev/null | sed 's|.*/||' | sort -u; true"), 10)?;
    let units: Vec<&str> = units.split_whitespace().filter(|u| !u.contains('@')).collect();
    if units.is_empty() {
        println!("{at}: {}; nothing was restarted: no unit starts it", if off { "the images' own" } else { "yours, until the phone restarts" });
    } else {
        sh(&format!("systemctl try-restart {}", units.join(" ")), 60)?;
        println!("{at}: {}; restarted {}", if off { "the images' own" } else { "yours, until the phone restarts" }, units.join(" "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_served_by_name() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a"), "hello").unwrap();
        let url = serve_at("127.0.0.1", vec![("a".into(), d.path().join("a"))]).unwrap();
        let get = |n: &str| {
            let mut s = TcpStream::connect(url.trim_start_matches("http://")).unwrap();
            s.write_all(format!("GET /{n} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).unwrap();
            let mut t = String::new();
            s.read_to_string(&mut t).unwrap();
            t
        };
        assert!(get("a").starts_with("HTTP/1.0 200") && get("a").ends_with("\r\n\r\nhello"));
        assert!(get("b").starts_with("HTTP/1.0 404"));
        assert_eq!(quoted("it's"), r"'it'\''s'");
    }
}
