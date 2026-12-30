//! `sh '<command>' [timeout]`: run a shell command on the phone over the dev link's telnet shell (busybox telnetd
//! on 10.42.0.2:2323: the RAM host's, or mship-telnet.service). The output and exit status are the command's.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::live;

pub const HOST: &str = "10.42.0.2:2323";

/// Telnet bytes without option negotiation, refusing every option.
fn strip_telnet(s: &mut TcpStream, d: &[u8], out: &mut Vec<u8>) -> std::io::Result<()> {
    let mut i = 0;
    while i < d.len() {
        if d[i] == 255 && i + 1 < d.len() {
            let c = d[i + 1];
            if (251..=254).contains(&c) && i + 2 < d.len() {
                s.write_all(&[255, if c == 251 || c == 252 { 254 } else { 252 }, d[i + 2]])?;
                i += 3;
                continue;
            }
            i += 2;
            continue;
        }
        out.push(d[i]);
        i += 1;
    }
    Ok(())
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' && it.peek() == Some(&'[') {
            it.next();
            for d in it.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Output without the prompt at its end (`# `, the RAM host's `~ # `)
fn without_prompt(s: &str) -> &str {
    let t = s.trim_end();
    let Some(t) = t.strip_suffix('#') else { return s };
    t.strip_suffix("~ ").or_else(|| t.strip_suffix("/ ")).unwrap_or(t)
}

/// What follows the start marker's line
fn after_start<'a>(s: &'a str, mark: &str) -> Option<&'a str> {
    s.split_once(&format!("{mark}B\n")).map(|(_, r)| r)
}

/// (output, exit status; None: timed out)
pub fn run(cmd: &str, timeout: Duration) -> Result<(String, Option<i32>)> {
    let mut s = TcpStream::connect_timeout(&HOST.parse()?, Duration::from_secs(5))?;
    s.set_read_timeout(Some(Duration::from_millis(200)))?;
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos() % 100_000_000;
    let mark = format!("ZQ{nonce}QZ");
    let mut buf = vec![];
    let mut raw = [0u8; 65536];
    let mut pump = |s: &mut TcpStream, buf: &mut Vec<u8>| -> std::io::Result<bool> {
        match s.read(&mut raw) {
            Ok(0) => Ok(false),
            Ok(n) => {
                let chunk = raw[..n].to_vec();
                strip_telnet(s, &chunk, buf)?;
                Ok(true)
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(true),
            Err(e) => Err(e),
        }
    };
    // the banner and prompt
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(600) {
        pump(&mut s, &mut buf)?;
    }
    buf.clear();
    // the markers are split in the command so their echo never matches; the output begins after the first one, whatever the
    // shell makes of the line before it (bash scrolls a long one), and no prompt follows it
    s.write_all(format!("stty -echo 2>/dev/null; PS1= PS2=; echo {0}''{1}B; {cmd}\necho {0}''{1} $?\n", &mark[..2], &mark[2..]).as_bytes())?;
    live::line("nsh", &format!("$ {}", cmd.replace('\n', " ; ").chars().take(300).collect::<String>()));
    let t = Instant::now();
    let mut rc = None;
    let mut shown = 0;
    while t.elapsed() < timeout {
        if !pump(&mut s, &mut buf)? {
            break;
        }
        if let Some(nl) = buf.iter().rposition(|b| *b == b'\n')
            && nl >= shown
        {
            for l in String::from_utf8_lossy(&buf[shown..nl]).replace('\r', "").split('\n') {
                let l = strip_ansi(l);
                if !l.trim().is_empty() && !l.contains("ZQ") && !l.contains("stty -echo") {
                    live::line("nsh", &l.chars().take(400).collect::<String>());
                }
            }
            shown = nl + 1;
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some(i) = text.find(&format!("{mark} ")) {
            let rest = &text[i + mark.len() + 1..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() && rest.len() > digits.len() {
                rc = digits.parse().ok();
                buf.truncate(i);
                break;
            }
        }
    }
    live::line("nsh", &rc.map_or(format!("TIMEOUT after {}s", timeout.as_secs()), |r| format!("exit={r}")));
    let text = strip_ansi(&String::from_utf8_lossy(&buf).replace('\r', ""));
    // the echoed first line (the command with stty) goes
    let text = after_start(&text, &mark).map_or(text.clone(), String::from);
    let text = text.split_once("stty -echo").map_or(text.clone(), |(_, r)| r.split_once('\n').map_or(String::new(), |(_, r)| r.to_string()));
    // the marker's line is read after the command: the shell's prompt for it comes before the marker
    let text = if rc.is_some() { without_prompt(&text) } else { &text };
    let lines: Vec<&str> = text.lines().filter(|l| !l.starts_with("echo ZQ") && !matches!(l.trim(), "~ #" | "/ #")).collect();
    Ok((lines.join("\n").trim().to_string(), rc))
}

pub fn main(cmd: &str, timeout: f64) -> Result<i32> {
    let (out, rc) = run(cmd, Duration::from_secs_f64(timeout))?;
    println!("{out}");
    Ok(rc.unwrap_or(124))
}

#[cfg(test)]
mod tests {
    use super::{after_start, without_prompt};

    #[test]
    fn the_echoed_command_is_not_output() {
        assert_eq!(after_start("<cho ZQ''1QZB; cat x\nZQ1QZB\n{\n}\n", "ZQ1QZ"), Some("{\n}\n"));
        assert_eq!(after_start("stty -echo; cat x\n", "ZQ1QZ"), None);
    }

    #[test]
    fn the_prompt_is_not_output() {
        assert_eq!(without_prompt("active\n# "), "active\n");
        assert_eq!(without_prompt("{}\n~ # "), "{}\n");
        assert_eq!(without_prompt("no newline# "), "no newline");
        assert_eq!(without_prompt("ends in ##\n# "), "ends in ##\n");
        assert_eq!(without_prompt("plain\n"), "plain\n");
    }
}
