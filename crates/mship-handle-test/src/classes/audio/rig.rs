//! The host side the audio cases look at: mship-audio's status, the PipeWire graph, what a node carries, the sound
//! card's own state. The cases take it as a trait: their tests run on a simulated phone (world.rs).

use std::io::Read;
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mship_core::protection::{Cards, Controls, State};
use serde_json::Value;

use super::dsp::RATE;

/// What a node carried: both channels, and when its first sample was (in `Rig::now`'s time).
#[derive(Debug, Clone, Default)]
pub struct Take {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub start_ms: f64,
}

impl Take {
    /// The take's part between two times.
    pub fn between(&self, from: f64, to: f64) -> Take {
        let at = |ms: f64| (((ms - self.start_ms).max(0.0) * RATE as f64 / 1000.0) as usize).min(self.left.len());
        let (a, b) = (at(from), at(to).max(at(from)));
        Take { left: self.left[a..b].to_vec(), right: self.right[a..b].to_vec(), start_ms: from.max(self.start_ms) }
    }
}

/// A sound card's PCM as the kernel reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Hw {
    pub state: String,
    pub hw_ptr: u64,
}

pub trait Rig {
    /// ms of a steady clock
    fn now(&self) -> f64;
    fn sleep(&mut self, ms: u64);
    /// mship-audio's `status`
    fn status(&mut self) -> Result<Value, String>;
    /// a file of /etc/mothership (null without it)
    fn conf(&self, file: &str) -> Value;
    /// `pw-dump`
    fn graph(&mut self) -> Result<Vec<Value>, String>;
    /// Record what a node carries (a sink: its monitor).
    fn record(&mut self, node: &str, sink: bool) -> Result<usize, String>;
    fn recorded(&mut self, id: usize) -> Take;
    fn hw(&self, card: &str, device: &str, playback: bool) -> Option<Hw>;
    /// the sound cards' ids
    fn cards(&self) -> Vec<String>;
    /// the sound cards' controls
    fn controls(&self) -> Box<dyn Controls>;
    /// A program of its own plays digital silence on hw:card,device: what `look` saw while it ran (empty: it was refused).
    /// Err: the device is busy.
    fn raw(&mut self, card: &str, device: &str, format: &str, look: &dyn Fn() -> State) -> Result<Vec<State>, String>;
    /// `<vm dir>/audio/jacks`, what the launcher tells the guest about the jack
    fn jacks(&self, dir: &Path) -> Option<String>;
    fn set_jacks(&mut self, dir: &Path, v: &str) -> Result<(), String>;
}

/// The name of a graph object.
pub fn node_name(o: &Value) -> &str {
    o["info"]["props"]["node.name"].as_str().unwrap_or_default()
}

fn of_type<'a>(g: &'a [Value], t: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
    let end = format!(":{t}");
    g.iter().filter(move |o| o["type"].as_str().is_some_and(|x| x.ends_with(&end)))
}

pub fn node<'a>(g: &'a [Value], name: &str) -> Option<&'a Value> {
    of_type(g, "Node").find(|n| node_name(n) == name)
}

/// The nodes `name`'s outputs are linked to.
pub fn links_from(g: &[Value], name: &str) -> Vec<String> {
    let by_id = |id: &Value| of_type(g, "Node").find(|n| &n["id"] == id).map(|n| node_name(n).to_string());
    let mut v: Vec<String> = of_type(g, "Link")
        .filter(|l| by_id(&l["info"]["output-node-id"]).as_deref() == Some(name))
        .filter_map(|l| by_id(&l["info"]["input-node-id"])).collect();
    v.sort();
    v.dedup();
    v
}

/// A node's ports: (name, channel), direction "in" / "out" (a sink's monitors are "out").
pub fn ports(g: &[Value], name: &str, direction: &str) -> Vec<(String, String)> {
    let Some(id) = node(g, name).map(|n| n["id"].clone()) else { return vec![] };
    let mut v: Vec<(u64, String, String)> = of_type(g, "Port")
        .filter(|p| p["info"]["props"]["node.id"] == id && p["info"]["props"]["port.direction"] == direction)
        .map(|p| {
            let s = |k: &str| p["info"]["props"][k].as_str().unwrap_or_default().to_string();
            (p["id"].as_u64().unwrap_or(0), s("port.name"), s("audio.channel"))
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, n, c)| (n, c)).collect()
}

struct Recording {
    child: Child,
    /// samples (interleaved f32) and the earliest start they allow
    got: Arc<Mutex<(Vec<f32>, f64)>>,
    reader: std::thread::JoinHandle<()>,
}

/// The phone.
pub struct Phone {
    begin: Instant,
    recordings: Vec<Option<Recording>>,
}

impl Phone {
    pub fn new() -> Self {
        Self { begin: Instant::now(), recordings: vec![] }
    }
}

/// A pw-* command in the session user's PipeWire (as mship-audio runs them); not root: the caller's own.
fn pw(args: &[&str]) -> Command {
    let mut c = Command::new(args[0]);
    c.args(&args[1..]).stdin(Stdio::null()).stderr(Stdio::null());
    if unsafe { libc::getuid() } == 0 {
        let name = std::ffi::CString::new("mship").unwrap();
        let p = unsafe { libc::getpwnam(name.as_ptr()) };
        let (uid, gid) = if p.is_null() { (1000, 1000) } else { unsafe { ((*p).pw_uid, (*p).pw_gid) } };
        c.uid(uid).gid(gid).env_clear().env("XDG_RUNTIME_DIR", format!("/run/user/{uid}")).env("PATH", "/usr/bin:/bin");
    }
    c
}

/// Ask a device service on its control socket.
pub fn ask(socket: &str, msg: &str) -> Result<String, String> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let me = std::env::temp_dir().join(format!("mship-test-{}-{n}.sock", std::process::id()));
    let _ = std::fs::remove_file(&me);
    let s = UnixDatagram::bind(&me).map_err(|e| format!("{}: {e}", me.display()))?;
    let r = (|| {
        s.set_read_timeout(Some(Duration::from_secs(6)))?;
        s.send_to(msg.as_bytes(), socket)?;
        let mut b = vec![0u8; 256 * 1024];
        let n = s.recv(&mut b)?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&b[..n]).into_owned())
    })();
    let _ = std::fs::remove_file(&me);
    r.map_err(|e| format!("{socket}: {e}"))
}

pub fn conf(file: &str) -> Value {
    std::fs::read_to_string(Path::new("/etc/mothership").join(file)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

impl Rig for Phone {
    fn now(&self) -> f64 {
        self.begin.elapsed().as_secs_f64() * 1000.0
    }

    fn sleep(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn status(&mut self) -> Result<Value, String> {
        serde_json::from_str(&ask("/run/mothership/audio.sock", "status")?).map_err(|e| format!("mship-audio's status: {e}"))
    }

    fn conf(&self, file: &str) -> Value {
        conf(file)
    }

    fn graph(&mut self) -> Result<Vec<Value>, String> {
        let o = pw(&["pw-dump", "--no-colors"]).output().map_err(|e| format!("pw-dump: {e}"))?;
        serde_json::from_slice(&o.stdout).map_err(|_| "PipeWire doesn't answer (pw-dump)".into())
    }

    fn record(&mut self, node: &str, sink: bool) -> Result<usize, String> {
        let me = format!("mship-test-{}-{}", std::process::id(), self.recordings.len());
        let props = format!("{{ node.name={me} node.autoconnect=false node.dont-reconnect=true }}");
        let mut child = pw(&["pw-record", "--raw", "--target", "0", "--rate", "48000", "--channels", "2", "--format", "f32",
                             "--latency", "10ms", "-P", &props, "-"])
            .stdout(Stdio::piped()).spawn().map_err(|e| format!("pw-record: {e}"))?;
        let mut out = child.stdout.take().unwrap();
        let got = Arc::new(Mutex::new((vec![], f64::MAX)));
        let (g, begin) = (got.clone(), self.begin);
        let reader = std::thread::spawn(move || {
            let (mut b, mut rest) = ([0u8; 16384], vec![]);
            while let Ok(n) = out.read(&mut b) {
                if n == 0 {
                    break;
                }
                let now = begin.elapsed().as_secs_f64() * 1000.0;
                rest.extend_from_slice(&b[..n]);
                let whole = rest.len() / 4 * 4;
                let mut g = g.lock().unwrap();
                g.0.extend(rest[..whole].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())));
                rest.drain(..whole);
                g.1 = g.1.min(now - (g.0.len() / 2) as f64 * 1000.0 / RATE as f64);
            }
        });
        self.recordings.push(Some(Recording { child, got, reader }));
        // link it by hand: which ports it hears must not be the session manager's choice
        let mut linked = 0;
        for _ in 0..40 {
            let graph = self.graph()?;
            let (ins, outs) = (ports(&graph, &me, "in"), ports(&graph, node, "out"));
            if ins.len() < 2 || outs.is_empty() {
                self.sleep(50);
                continue;
            }
            for (n, i) in ins.iter().enumerate() {
                let o = outs.iter().find(|o| o.1 == i.1).or_else(|| outs.get(n)).unwrap_or(&outs[0]);
                let ok = pw(&["pw-link", &format!("{node}:{}", o.0), &format!("{me}:{}", i.0)]).status().is_ok_and(|s| s.success());
                linked += usize::from(ok);
            }
            break;
        }
        let id = self.recordings.len() - 1;
        if linked < 2 {
            self.recorded(id);
            return Err(format!("could not listen to {}{node} (pw-link)", if sink { "the monitor of " } else { "" }));
        }
        Ok(id)
    }

    fn recorded(&mut self, id: usize) -> Take {
        let Some(mut r) = self.recordings.get_mut(id).and_then(Option::take) else { return Take::default() };
        unsafe { libc::kill(r.child.id() as i32, libc::SIGTERM) };
        let _ = r.child.wait();
        let _ = r.reader.join();
        let g = r.got.lock().unwrap();
        Take {
            left: g.0.iter().step_by(2).copied().collect(),
            right: g.0.iter().skip(1).step_by(2).copied().collect(),
            start_ms: if g.0.is_empty() { self.now() } else { g.1 },
        }
    }

    fn hw(&self, card: &str, device: &str, playback: bool) -> Option<Hw> {
        let dir = format!("/proc/asound/card{card}/pcm{device}{}", if playback { 'p' } else { 'c' });
        let s = std::fs::read_to_string(format!("{dir}/sub0/status")).ok()?;
        let field = |k: &str| s.lines().find_map(|l| l.split_once(':').filter(|(a, _)| a.trim() == k).map(|(_, v)| v.trim().to_string()));
        Some(Hw {
            state: field("state").unwrap_or_else(|| s.lines().next().unwrap_or_default().trim().to_string()),
            hw_ptr: field("hw_ptr").and_then(|v| v.parse().ok()).unwrap_or(0),
        })
    }

    fn cards(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir("/proc/asound").into_iter().flatten().flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("card") && e.path().is_dir())
            .filter_map(|e| std::fs::read_to_string(e.path().join("id")).ok()).map(|s| s.trim().to_string()).collect();
        v.sort();
        v
    }

    fn controls(&self) -> Box<dyn Controls> {
        Box::new(Cards)
    }

    fn raw(&mut self, card: &str, device: &str, format: &str, look: &dyn Fn() -> State) -> Result<Vec<State>, String> {
        let closed = |h: Option<Hw>| h.is_none_or(|h| h.state == "closed");
        // PipeWire lets go of a device a few seconds after its last sound
        let free = (0..40).any(|n| {
            if n > 0 {
                std::thread::sleep(Duration::from_millis(250));
            }
            closed(self.hw(card, device, true))
        });
        if !free {
            return Err(format!("hw:{card},{device} is in use"));
        }
        let mut child = Command::new("aplay")
            .args(["-q", "-D", &format!("hw:{card},{device}"), "-t", "raw", "-f", format, "-r", "48000", "-c", "2", "-d", "2", "/dev/zero"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| format!("aplay: {e}"))?;
        let mut seen = vec![];
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(200));
            let runs = || self.hw(card, device, true).is_some_and(|h| h.state == "RUNNING");
            if runs() {
                let state = look();
                // not read just as it ended
                if runs() {
                    seen.push(state);
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        Ok(seen)
    }

    fn jacks(&self, dir: &Path) -> Option<String> {
        std::fs::read_to_string(dir.join("audio/jacks")).ok()
    }

    fn set_jacks(&mut self, dir: &Path, v: &str) -> Result<(), String> {
        let p = dir.join("audio/jacks");
        std::fs::write(&p, v).map_err(|e| format!("{}: {e}", p.display()))
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        for r in self.recordings.iter_mut().flatten() {
            let _ = r.child.kill();
            let _ = r.child.wait();
        }
    }
}
