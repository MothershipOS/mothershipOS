//! The page, its WebSocket and the agents' questions, on 127.0.0.1 only.
//!
//! - the Host must be this computer: a page of another site can't reach it by pointing its own name here
//! - the WebSocket takes only our own page's Origin; what changes something is POST with a header no other site can send
//! - the page loads nothing from outside, and may not

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::App;

pub fn serve(l: TcpListener, app: Arc<App>) {
    for c in l.incoming().flatten() {
        let app = app.clone();
        std::thread::spawn(move || {
            let _ = c.set_nodelay(true);
            let _ = c.set_write_timeout(Some(Duration::from_secs(10)));
            let _ = connection(c, &app);
        });
    }
}

struct Request {
    post: bool,
    path: String,
    query: Vec<(String, String)>,
    head: Vec<(String, String)>,
    body: Vec<u8>,
}

fn here(host: &str) -> bool {
    matches!(host.rsplit_once(':').map_or(host, |h| h.0), "127.0.0.1" | "localhost")
}

impl Request {
    fn get(&self, k: &str) -> Option<&str> {
        self.query.iter().find(|q| q.0 == k).map(|q| q.1.as_str())
    }

    fn number(&self, k: &str) -> Result<Option<f64>> {
        self.get(k).map(|v| v.parse::<f64>().ok().filter(|v| v.is_finite()).with_context(|| format!("{k}={v}"))).transpose()
    }

    fn header(&self, k: &str) -> &str {
        self.head.iter().find(|h| h.0.eq_ignore_ascii_case(k)).map_or("", |h| &h.1)
    }

    fn read(r: &mut impl BufRead) -> Result<Option<Request>> {
        let mut lines = vec![];
        loop {
            let mut line = String::new();
            let n = r.take(8192).read_line(&mut line)?;
            if n == 0 && lines.is_empty() {
                return Ok(None);
            }
            ensure!(n > 0 && line.ends_with('\n') && lines.len() < 100, "odd request");
            let line = line.trim_end().to_string();
            if line.is_empty() {
                break;
            }
            lines.push(line);
        }
        let mut first = lines.first().context("empty")?.split(' ');
        let (method, target) = (first.next().context("method")?, first.next().context("target")?);
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let mut q = Request {
            post: match method {
                "GET" => false,
                "POST" => true,
                _ => bail!("method {method}"),
            },
            path: path.into(),
            query: query.split('&').filter_map(|p| p.split_once('=')).map(|(a, b)| (a.into(), b.into())).collect(),
            head: lines[1..].iter().filter_map(|l| l.split_once(':')).map(|(a, b)| (a.trim().into(), b.trim().into())).collect(),
            body: vec![],
        };
        let n = q.header("content-length");
        let n: usize = if n.is_empty() { 0 } else { n.parse()? };
        ensure!(n <= 65536 && q.header("transfer-encoding").is_empty(), "too long");
        q.body = vec![0; n];
        r.read_exact(&mut q.body)?;
        Ok(Some(q))
    }
}

type Answer = (&'static str, Vec<u8>);

fn connection(c: TcpStream, app: &App) -> Result<()> {
    let mut w = c.try_clone()?;
    let mut r = BufReader::new(c);
    while let Some(q) = Request::read(&mut r)? {
        if q.path == "/ws" {
            return socket(&q, r, w, app);
        }
        let (code, (kind, body)) = match answer(&q, app) {
            Ok(a) => ("200 OK", a),
            Err(e) => ("400 Bad Request", ("application/json", json!({"error": format!("{e:#}")}).to_string().into_bytes())),
        };
        write!(
            w,
            "HTTP/1.1 {code}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
             Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'\r\n\r\n",
            body.len()
        )?;
        w.write_all(&body)?;
        if q.post && q.path == "/api/end" && code == "200 OK" {
            std::process::exit(0);
        }
    }
    Ok(())
}

fn answer(q: &Request, app: &App) -> Result<Answer> {
    ensure!(here(q.header("host")), "this address isn't audio-scope's");
    let page = |kind, s: &str| Ok((kind, s.as_bytes().to_vec()));
    let say = |v: &Value| Ok(("application/json", v.to_string().into_bytes()));
    if q.post {
        ensure!(!q.header("x-audio-scope").is_empty(), "only audio-scope's own page and programs with the header X-Audio-Scope");
        let v: Value = if q.body.is_empty() { json!({}) } else { serde_json::from_slice(&q.body).context("no JSON")? };
        match q.path.as_str() {
            "/api/command" => app.command(&v)?,
            "/api/mark" => app.mark(v["note"].as_str().unwrap_or(""), v["t"].as_f64())?,
            "/api/log" => app.log(v["on"].as_bool().context("on?")?)?,
            // answered before the program ends
            "/api/end" => return say(&match crate::finish(app) {
                Ok(()) => json!({"ok": true}),
                Err(e) => json!({"error": format!("{e:#}")}),
            }),
            "/api/record" => app.record(v["on"].as_bool().context("on?")?)?,
            p => bail!("no {p}"),
        }
        return say(&json!({"ok": true, "log": app.store().log.as_ref().map(crate::log::Log::json)}));
    }
    match q.path.as_str() {
        "/" => page("text/html; charset=utf-8", include_str!("../page/index.html")),
        "/scope.css" => page("text/css; charset=utf-8", include_str!("../page/scope.css")),
        "/scope.js" => page("text/javascript; charset=utf-8", include_str!("../page/scope.js")),
        "/api/status" => {
            let mut v = app.store().status();
            // a page of another build loads itself again
            v["page"] = json!(crc32fast::hash(concat!(include_str!("../page/index.html"), include_str!("../page/scope.css"), include_str!("../page/scope.js")).as_bytes()));
            say(&v)
        }
        "/api/summary" | "/api/picture.png" => {
            let s = app.store();
            let to = q.number("to")?.map_or(s.last + 1, |t| s.time(t));
            let from = match q.number("from")? {
                Some(f) => s.time(f),
                None => to - (q.number("last")?.unwrap_or(10.0) * 1e9) as i64,
            };
            ensure!(from < to, "from is after to");
            if q.path == "/api/summary" {
                return say(&s.summary(from, to));
            }
            let (rows, events) = s.rows(from, to);
            let (title, span) = (format!("{}, {:.1} s to {:.1} s", s.hello["phone"].as_str().unwrap_or("no phone"), s.seconds(from), s.seconds(to)), (s.seconds(from), s.seconds(to)));
            // drawn outside the lock: it takes a moment
            drop(s);
            Ok(("image/png", crate::plot::picture(&title, span, &rows, &events)))
        }
        // first a JSON line, then 16-bit samples
        "/api/raw" => {
            let (from, rate, channels, v) = app.store().raw(q.get("source").context("source")?, q.number("from")?.context("from")?, q.number("seconds")?.unwrap_or(1.0))?;
            let mut b = format!("{}\n", json!({"from": from, "rate": rate, "channels": channels})).into_bytes();
            v.iter().for_each(|x| b.extend(x.to_le_bytes()));
            Ok(("application/octet-stream", b))
        }
        p => bail!("no {p}"),
    }
}

// ---------------------------------------------------------------- WebSocket (RFC 6455)

fn sha1(b: &[u8]) -> [u8; 20] {
    let mut h = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476, 0xc3d2_e1f0];
    let mut m = b.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend((b.len() as u64 * 8).to_be_bytes());
    for c in m.chunks_exact(64) {
        let mut w = [0u32; 80];
        w.iter_mut().zip(c.chunks_exact(4)).for_each(|(w, b)| *w = u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, w) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => (b & c | !b & d, 0x5a82_7999),
                1 => (b ^ c ^ d, 0x6ed9_eba1),
                2 => (b & c | b & d | c & d, 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6u32),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*w);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        h.iter_mut().zip([a, b, c, d, e]).for_each(|(h, x)| *h = h.wrapping_add(x));
    }
    let mut out = [0; 20];
    out.chunks_exact_mut(4).zip(h).for_each(|(o, h)| o.copy_from_slice(&h.to_be_bytes()));
    out
}

fn base64(b: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    b.chunks(3).flat_map(|c| {
        let n = c.iter().fold(0u32, |a, x| a << 8 | u32::from(*x)) << (8 * (3 - c.len()));
        (0..4).map(move |i| if i > c.len() { '=' } else { A[(n >> (18 - 6 * i)) as usize & 63] as char })
    }).collect()
}

fn message(w: &mut impl Write, kind: u8, b: &[u8]) -> std::io::Result<()> {
    let mut h = vec![0x80 | kind];
    match b.len() {
        n if n < 126 => h.push(n as u8),
        n if n < 65536 => {
            h.push(126);
            h.extend((n as u16).to_be_bytes());
        }
        n => {
            h.push(127);
            h.extend((n as u64).to_be_bytes());
        }
    }
    w.write_all(&h)?;
    w.write_all(b)
}

fn socket(q: &Request, mut r: BufReader<TcpStream>, mut w: TcpStream, app: &App) -> Result<()> {
    let origin = q.header("origin").strip_prefix("http://").unwrap_or("");
    ensure!(here(q.header("host")) && origin == q.header("host"), "only audio-scope's own page");
    let key = q.header("sec-websocket-key");
    ensure!(!key.is_empty(), "no WebSocket");
    let accept = base64(&sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
    write!(w, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n")?;
    // the page asks for the time twice a second
    w.set_read_timeout(Some(Duration::from_secs(3)))?;
    let w = Arc::new(std::sync::Mutex::new(w));
    app.watching.fetch_add(1, Relaxed);
    let result = watch(&mut r, &w, app);
    let _ = w.lock().expect("ok").shutdown(std::net::Shutdown::Both);
    if app.watching.fetch_sub(1, Relaxed) == 1 {
        app.page_gone(true);
    }
    result
}

fn watch(r: &mut BufReader<TcpStream>, w: &Arc<std::sync::Mutex<TcpStream>>, app: &App) -> Result<()> {
    let (before, new) = app.store().page();
    let own = w.clone();
    std::thread::spawn(move || {
        let send = |b: &[u8]| message(&mut *own.lock().expect("ok"), 2, b).is_ok();
        for part in before.chunks(2000) {
            if !send(&part.iter().flat_map(|f| f.iter().copied()).collect::<Vec<u8>>()) {
                return;
            }
        }
        while let Ok(f) = new.recv() {
            let mut b = f.to_vec();
            while let Some(f) = (b.len() < 1 << 20).then(|| new.try_recv().ok()).flatten() {
                b.extend(&*f);
            }
            if !send(&b) {
                return;
            }
        }
        // the page is too slow or the program ends
        let _ = own.lock().expect("ok").shutdown(std::net::Shutdown::Both);
    });
    loop {
        // a page that no longer asks can't stop its sound either
        if let Err(e) = r.fill_buf() {
            ensure!(matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), e);
            app.page_gone(false);
            continue;
        }
        let mut h = [0u8; 2];
        r.read_exact(&mut h)?;
        let n = (h[1] & 127) as usize;
        ensure!(h[1] & 128 != 0 && n < 126, "odd message");
        let mut b = vec![0u8; 4 + n];
        r.read_exact(&mut b)?;
        let text: Vec<u8> = b[4..].iter().enumerate().map(|(i, x)| x ^ b[i % 4]).collect();
        match h[0] & 15 {
            // the page's clock; the answer has the phone's
            1 => {
                let t = {
                    let s = app.store();
                    s.seconds(crate::now() + s.offset)
                };
                let t = format!("{{\"pong\":{},\"t\":{t}}}", String::from_utf8_lossy(&text).parse::<f64>()?);
                message(&mut *w.lock().expect("ok"), 1, t.as_bytes())?;
            }
            8 => return Ok(()),
            9 => message(&mut *w.lock().expect("ok"), 10, &text)?,
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handshake() {
        // the example of RFC 6455
        assert_eq!(base64(&sha1(b"dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11")), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        let hex = |b: &[u8]| sha1(b).iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        for n in [55, 56, 63, 64, 119, 120] {
            assert_eq!(hex(&vec![b'a'; n]).len(), 40);
        }
        assert_eq!(hex(&[b'a'; 64]), "0098ba824b5c16427bd7a1122a5a442a25ec644d");
    }

    #[test]
    fn requests() {
        let ask = |s: &str| Request::read(&mut s.as_bytes());
        let q = ask("POST /api/x?a=2 HTTP/1.1\r\nHost: localhost:8020\r\nContent-Length: 2\r\n\r\n{}").unwrap().unwrap();
        assert!(q.post && q.body == b"{}" && q.number("a").unwrap() == Some(2.0) && here(q.header("HOST")));
        assert!(!here("evil.example") && !here("127.0.0.1.evil.example:80") && !here(""));
        assert!(ask("GET / HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n").is_err() && ask("").unwrap().is_none());
    }
}
