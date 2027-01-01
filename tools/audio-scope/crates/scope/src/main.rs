//! `audio-scope`: the live view and the fast log of a phone's audio. `audio-scope start` puts the phone's program on the phone and
//! serves the page at http://127.0.0.1:8021/. The other commands ask it, for agents: the same data as the page.

mod dsp;
mod http;
mod log;
mod phone;
mod plot;
mod store;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use store::Store;

const PAGE: &str = "127.0.0.1:8021";

#[derive(Parser)]
#[command(name = "audio-scope", version, about = "Live view and fast log of a phone's audio")]
struct Cli {
    /// where the page is; the other commands ask there
    #[arg(long, global = true, env = "AUDIO_SCOPE_PAGE", default_value = PAGE)]
    page: SocketAddr,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Put the program on the phone, start it, and serve the page until Ctrl+C or `end`
    Start {
        /// the phone's description; without it devices/<phone>/tools/audio-scope.json or phones/<phone>.json, else what can be found by itself
        #[arg(long)]
        file: Option<PathBuf>,
        /// a WAV file, 16 bit at 48 kHz, for the test sound "clip"
        #[arg(long)]
        clip: Option<PathBuf>,
        /// this PC's own sound instead of a phone's
        #[arg(long, conflicts_with = "clip")]
        this_pc: bool,
        /// a made-up phone
        #[arg(long, conflicts_with_all = ["file", "clip", "this_pc"])]
        simulated: bool,
        /// don't open the page in the browser
        #[arg(long)]
        no_browser: bool,
    },
    /// End it all: the page, the phone's program, and what was put on the phone
    End,
    /// Write a first description of the phone: what can be found by itself
    Init {
        /// where to; without it devices/<phone>/tools/audio-scope.json, or phones/<phone>.json if that device has no folder yet
        file: Option<PathBuf>,
        #[arg(long)]
        this_pc: bool,
    },
    /// Is a description right?
    Check { file: PathBuf },
    /// Show a log's folder again
    Replay { log: PathBuf },
    /// What is there now: levels, values, states, the last events (JSON)
    Status,
    /// The last seconds, or from one time to another, as numbers (JSON)
    Snapshot {
        /// seconds
        #[arg(long, default_value_t = 10.0)]
        last: f64,
        /// the page's time, seconds
        #[arg(long, requires = "to")]
        from: Option<f64>,
        #[arg(long, requires = "from")]
        to: Option<f64>,
        /// also as a picture, into this file
        #[arg(long)]
        png: Option<PathBuf>,
    },
    /// Until a value of `status`.now is so, e.g. 'faults > 0' or 'pcm:speaker == RUNNING'; fails when the time is over
    Wait {
        what: String,
        #[arg(long, default_value_t = 60.0)]
        seconds: f64,
    },
    /// Play a sequence and measure every step (JSON): [{"name": "...", "play": {"source": "speaker", "sound": "tone", "hz": 1000, "db": -30, "seconds": 2}, "volume": {"source": "speaker", "value": 1}, "from": 0.5, "to": 1.9}, ...]
    Run { file: PathBuf },
    /// One command to the phone, e.g. '{"do": "mics", "on": true}'
    Do { command: String },
    /// Silence everything at once
    Stop,
    /// The outputs on again
    Unmute,
    /// A mark in the graphs and the log
    Mark { note: String },
    /// Start or stop the log
    Log {
        #[arg(value_parser = ["on", "off"])]
        on: String,
    },
}

pub fn now() -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid place for the answer
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec * 1_000_000_000 + t.tv_nsec
}

#[derive(Default)]
pub struct App {
    store: Mutex<Store>,
    phone: Mutex<Option<TcpStream>>,
    /// pages that are open
    watching: std::sync::atomic::AtomicU32,
    /// a page started the test sound: it ends when no page is left
    by_page: std::sync::atomic::AtomicBool,
    mics_by_page: std::sync::atomic::AtomicBool,
    /// what has to be taken off a phone at the end
    loaded: Mutex<Option<phone::Way>>,
}

/// Before the program ends: the log is whole, and nothing stays on the phone.
pub fn finish(app: &App) -> Result<()> {
    let _ = app.log(false);
    let way = app.loaded.lock().unwrap_or_else(PoisonError::into_inner).take();
    way.map_or(Ok(()), |w| w.unload())
}

/// Ctrl+C, a closed terminal, or a kill.
fn end_well(app: &Arc<App>) {
    // SAFETY: plain sets of signals, blocked before any other thread starts
    let set = unsafe {
        let mut set = std::mem::zeroed::<libc::sigset_t>();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    let app = app.clone();
    std::thread::spawn(move || {
        let mut s = 0;
        // SAFETY: a valid set, and a place for the answer
        unsafe { libc::sigwait(&set, &mut s) };
        let end = finish(&app);
        if let Err(e) = &end {
            eprintln!("audio-scope: {e:#}");
        }
        std::process::exit(i32::from(end.is_err()));
    });
}

impl App {
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn command(&self, v: &Value) -> Result<()> {
        ensure!(v["do"].is_string(), "do what?");
        if v["do"] == "mics" {
            self.mics_by_page.store(v["page"] == true, std::sync::atomic::Ordering::Relaxed);
        }
        if v["do"] == "play" {
            self.by_page.store(v["page"] == true, std::sync::atomic::Ordering::Relaxed);
        }
        let mut p = self.phone.lock().unwrap_or_else(PoisonError::into_inner);
        wire::send(p.as_mut().context("the phone isn't connected")?, wire::COMMAND, 0, v.to_string().as_bytes()).context("the phone")
    }

    /// The last page is lost, or (`closed`) was closed: nobody sees what it started, so that ends.
    pub fn page_gone(&self, closed: bool) {
        let _ = self.record(false);
        if closed && self.mics_by_page.swap(false, std::sync::atomic::Ordering::Relaxed) {
            let _ = self.command(&json!({"do": "mics", "on": false}));
        }
        if self.by_page.swap(false, std::sync::atomic::Ordering::Relaxed) {
            let _ = self.command(&json!({"do": "quiet"}));
        }
    }

    /// `at`: seconds on the page's time axis, else now.
    pub fn mark(&self, note: &str, at: Option<f64>) -> Result<()> {
        let mut s = self.store();
        ensure!(!s.hello.is_null(), "there is no phone yet");
        let v = json!({"type": "mark", "level": "info", "text": note.chars().take(500).collect::<String>()});
        match at {
            Some(t) => {
                let t = s.time(t);
                s.take(wire::Head { kind: wire::EVENT, source: 0, t }, v.to_string().as_bytes())
            }
            None => s.own(wire::EVENT, &v),
        }
    }

    pub fn log(&self, on: bool) -> Result<()> {
        let mut s = self.store();
        if !on {
            s.log = None;
        } else if s.log.is_none() {
            ensure!(!s.hello.is_null(), "there is no phone yet");
            s.log = Some(log::Log::start(&log::home()?, &stamp(), &s.held())?);
        }
        Ok(())
    }

    pub fn record(&self, on: bool) -> Result<()> {
        if on {
            self.log(true)?;
        }
        self.store().log.as_mut().map_or(Ok(()), |l| l.record(on))
    }
}

/// Local time, for a folder's name.
fn stamp() -> String {
    // SAFETY: plain numbers, and valid places for the answers
    unsafe {
        let mut t = 0;
        libc::time(&mut t);
        let mut d = std::mem::zeroed::<libc::tm>();
        libc::localtime_r(&t, &mut d);
        format!("{:04}-{:02}-{:02}_{:02}-{:02}-{:02}", d.tm_year + 1900, d.tm_mon + 1, d.tm_mday, d.tm_hour, d.tm_min, d.tm_sec)
    }
}

/// Connects again and again.
fn link(app: &Arc<App>, at: SocketAddr) {
    loop {
        let e = one(app, at).unwrap_err();
        *app.phone.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let mut s = app.store();
        if s.connected {
            s.connected = false;
            let _ = s.own(wire::EVENT, &json!({"type": "link", "level": "error", "text": format!("the phone's program is gone: {e:#}")}));
        }
        s.trouble = format!("{at}: {e:#}");
        drop(s);
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn one(app: &Arc<App>, at: SocketAddr) -> Result<()> {
    let c = TcpStream::connect_timeout(&at, Duration::from_secs(2))?;
    c.set_nodelay(true)?;
    c.set_read_timeout(Some(Duration::from_secs(5)))?;
    *app.phone.lock().unwrap_or_else(PoisonError::into_inner) = Some(c.try_clone()?);
    let (mut pinged, mut ways) = (Instant::now() - Duration::from_secs(9), std::collections::VecDeque::new());
    let mut r = std::io::BufReader::with_capacity(1 << 18, c.try_clone()?);
    loop {
        let (h, p) = wire::read(&mut r)?;
        if h.kind == wire::PONG {
            let sent = i64::from_le_bytes(p[..].try_into()?);
            let back = now();
            ways.push_back((back - sent, h.t - (sent + back) / 2));
            if ways.len() > 20 {
                ways.pop_front();
            }
            // the shortest way tells the clocks' difference best
            let best = *ways.iter().min().expect("just pushed");
            let mut s = app.store();
            (s.rtt, s.offset) = best;
            continue;
        }
        let mut s = app.store();
        s.take(h, &p)?;
        if h.kind == wire::HELLO {
            (s.connected, s.trouble) = (true, String::new());
            s.offset = h.t - now();
        }
        drop(s);
        if pinged.elapsed() > Duration::from_millis(500) {
            pinged = Instant::now();
            let mut p = app.phone.lock().unwrap_or_else(PoisonError::into_inner);
            wire::send(p.as_mut().context("closed")?, wire::PING, 0, &now().to_le_bytes())?;
        }
    }
}

/// The phone's program on this PC, gone with this one.
struct Here(Child);

impl Drop for Here {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn here(config: &std::ffi::OsStr) -> Result<(Here, SocketAddr)> {
    use std::io::BufRead;
    use std::os::unix::process::CommandExt;
    let program = phone::own_program()?;
    let mut c = Command::new(&program);
    c.arg("run").arg(config).arg("127.0.0.1:0").stdout(std::process::Stdio::piped());
    // SAFETY: only a system call between fork and exec
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    };
    let mut c = c.spawn().with_context(|| program.display().to_string())?;
    let mut line = String::new();
    std::io::BufReader::new(c.stdout.take().expect("piped")).read_line(&mut line)?;
    let at = line.trim().rsplit(' ').next().unwrap_or("").parse().context("the program didn't start")?;
    Ok((Here(c), at))
}

// ---------------------------------------------------------------- asking the running one

/// The running one, from `--page`.
static AT: std::sync::OnceLock<SocketAddr> = std::sync::OnceLock::new();

fn ask(method: &str, path: &str, body: &Value) -> Result<Value> {
    let v: Value = serde_json::from_slice(&get(method, path, &if method == "POST" { body.to_string() } else { String::new() })?)?;
    if let Some(e) = v["error"].as_str() {
        bail!("{e}");
    }
    Ok(v)
}

fn get(method: &str, path: &str, body: &str) -> Result<Vec<u8>> {
    let at = AT.get().expect("set first");
    let mut c = TcpStream::connect(at).with_context(|| format!("audio-scope isn't running at {at}"))?;
    write!(c, "{method} {path} HTTP/1.1\r\nHost: {at}\r\nX-Audio-Scope: 1\r\nContent-Length: {}\r\n\r\n{body}", body.len())?;
    c.shutdown(std::net::Shutdown::Write)?;
    let mut all = vec![];
    c.read_to_end(&mut all)?;
    let at = all.windows(4).position(|w| w == b"\r\n\r\n").context("no answer")?;
    Ok(all.split_off(at + 4))
}

fn say(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).expect("JSON"));
}

/// `name op value`
fn holds(what: &str, now: &Value) -> Result<bool> {
    let (at, op) = ["==", "!=", ">=", "<=", ">", "<"].iter().filter_map(|o| Some((what.find(o)?, *o))).min_by_key(|x| (x.0, 2 - x.1.len())).context("a comparison: name > 1, name == word")?;
    let (name, value) = (what[..at].trim(), what[at + op.len()..].trim());
    let v = now.get(name).with_context(|| format!("no value {name:?}; there are: {}", now.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default()))?;
    if let (Some(a), Ok(b)) = (v.as_f64(), value.parse::<f64>()) {
        return Ok(match op {
            "==" => a == b,
            "!=" => a != b,
            ">=" => a >= b,
            "<=" => a <= b,
            ">" => a > b,
            _ => a < b,
        });
    }
    let same = v.as_str() == Some(value);
    match op {
        "==" => Ok(same),
        "!=" => Ok(!same),
        _ if v.is_null() => Ok(false),
        _ => bail!("{name} is {v}, not a number"),
    }
}

fn wait(what: &str, seconds: f64) -> Result<Value> {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    loop {
        let s = ask("GET", "/api/status", &Value::Null)?;
        if holds(what, &s["now"])? {
            return Ok(s);
        }
        ensure!(Instant::now() < end, "not within {seconds} s: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn run(file: &std::path::Path) -> Result<Value> {
    let steps: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(file)?).context("a list of steps")?;
    let mut all = vec![];
    for (i, s) in steps.iter().enumerate() {
        let name = s["name"].as_str().map_or_else(|| format!("step {}", i + 1), Into::into);
        let mut play = s["play"].clone();
        let seconds = play["seconds"].as_f64().unwrap_or(3.0);
        let (from, to) = (s["from"].as_f64().unwrap_or(0.5), s["to"].as_f64().unwrap_or(seconds));
        ensure!(from < to && to <= 600.0, "{name}: from {from} to {to}");
        if let Some(v) = s["volume"].as_object() {
            let mut v = v.clone();
            v.insert("do".into(), json!("volume"));
            ask("POST", "/api/command", &Value::Object(v))?;
        }
        ask("POST", "/api/mark", &json!({"note": name}))?;
        let start = ask("GET", "/api/status", &Value::Null)?["t"].as_f64().context("t")?;
        if play.is_object() {
            play["do"] = json!("play");
            ask("POST", "/api/command", &play)?;
        }
        std::thread::sleep(Duration::from_secs_f64(to.max(if play.is_object() { seconds } else { 0.0 }) + 0.4));
        let mut v = ask("GET", &format!("/api/summary?from={}&to={}", start + from, start + to), &Value::Null)?;
        let bad: Vec<Value> = v["events"].as_array().into_iter().flatten().filter(|e| e["level"] == "error").cloned().collect();
        v.as_object_mut().expect("an object").retain(|k, _| k != "states" && k != "events");
        all.push(json!({"name": name, "play": s["play"], "measured": v, "errors": bad}));
        // a sequence doesn't go on into trouble
        if !bad.is_empty() && s["go_on"] != true {
            let _ = ask("POST", "/api/command", &json!({"do": "quiet"}));
            all.push(json!({"name": "ended after errors"}));
            break;
        }
    }
    Ok(json!(all))
}

fn listen(at: SocketAddr) -> Result<TcpListener> {
    TcpListener::bind(at).with_context(|| format!("{at} (does it run already? `audio-scope end` ends it, --page takes another place)"))
}

fn show(l: TcpListener, app: Arc<App>, no_browser: bool) -> Result<()> {
    let url = format!("http://{}/", l.local_addr()?);
    println!("{url}");
    if !no_browser && ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|k| std::env::var_os(k).is_some()) {
        use std::os::unix::process::CommandExt;
        let quiet = std::process::Stdio::null;
        // a browser it starts outlives this program
        let _ = Command::new("xdg-open").arg(&url).stdin(quiet()).stdout(quiet()).stderr(quiet()).process_group(0).spawn();
    }
    http::serve(l, app);
    Ok(())
}

fn main() -> Result<()> {
    let post = |path: &str, v: Value| ask("POST", path, &v).map(|v| say(&v));
    let cli = Cli::parse();
    ensure!(cli.page.ip().is_loopback(), "{}: only this computer", cli.page);
    AT.set(cli.page).expect("only here");
    match cli.cmd {
        Cmd::Start { file, clip, this_pc, simulated, no_browser } => {
            let app = Arc::new(App::default());
            end_well(&app);
            let l = listen(cli.page)?;
            let mut own = None;
            let at = if simulated || this_pc {
                let (h, at) = here(match &file {
                    Some(f) => f.as_os_str(),
                    None => std::ffi::OsStr::new(if simulated { "simulated" } else { "auto" }),
                })?;
                own = Some(h);
                at
            } else {
                let way = phone::Way::find()?;
                let start = phone::Start::new(&way, file, clip)?;
                *app.loaded.lock().unwrap_or_else(PoisonError::into_inner) = Some(way.clone());
                start.go(&way).inspect_err(|_| {
                    let _ = finish(&app);
                })?
            };
            let to = app.clone();
            std::thread::spawn(move || link(&to, at));
            show(l, app, no_browser)?;
            drop(own);
        }
        Cmd::End => {
            if TcpStream::connect(cli.page).is_ok() {
                ask("POST", "/api/end", &json!({}))?;
            } else {
                phone::Way::find()?.unload()?;
            }
            println!("ended");
        }
        Cmd::Init { file, this_pc } => phone::init(file, this_pc)?,
        Cmd::Check { file } => print!("{}", phone::check(&file)?),
        Cmd::Replay { log } => {
            let app = Arc::new(App::default());
            let l = listen(cli.page)?;
            let b = std::fs::read(log.join("scope.frames")).with_context(|| log.display().to_string())?;
            let mut r = &b[..];
            let mut s = app.store();
            // a log that was cut off ends in the middle of a frame
            while let Ok((h, p)) = wire::read(&mut r) {
                s.take(h, &p)?;
            }
            s.trouble = format!("a log: {}", log.display());
            drop(s);
            show(l, app, true)?;
        }
        Cmd::Status => say(&ask("GET", "/api/status", &Value::Null)?),
        Cmd::Snapshot { last, from, to, png } => {
            let v = ask("GET", &from.zip(to).map_or(format!("/api/summary?last={last}"), |(a, b)| format!("/api/summary?from={a}&to={b}")), &Value::Null)?;
            if let Some(p) = png {
                std::fs::write(&p, get("GET", &format!("/api/picture.png?from={}&to={}", v["from"], v["to"]), "")?).with_context(|| p.display().to_string())?;
            }
            say(&v);
        }
        Cmd::Wait { what, seconds } => say(&wait(&what, seconds)?["now"]),
        Cmd::Run { file } => say(&run(&file)?),
        Cmd::Do { command } => post("/api/command", serde_json::from_str(&command).context("JSON")?)?,
        Cmd::Stop => post("/api/command", json!({"do": "stop"}))?,
        Cmd::Unmute => post("/api/command", json!({"do": "unmute"}))?,
        Cmd::Mark { note } => post("/api/mark", json!({"note": note}))?,
        Cmd::Log { on } => post("/api/log", json!({"on": on == "on"}))?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparisons() {
        let v = json!({"faults": 2, "pcm:speaker": "RUNNING", "x": null});
        for (s, is) in [("faults>1", true), ("faults >= 3", false), ("faults == 2", true), ("pcm:speaker == RUNNING", true), ("pcm:speaker != RUNNING", false), ("x > 1", false)] {
            assert_eq!(holds(s, &v).unwrap(), is, "{s}");
        }
        assert!(holds("nothing > 1", &v).is_err() && holds("faults", &v).is_err());
    }
}
