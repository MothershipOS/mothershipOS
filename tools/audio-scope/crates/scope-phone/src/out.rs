//! What waits for the PC. Never blocks who gives: what the PC doesn't fetch in time is dropped and counted.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const MOST: usize = 8 << 20;

pub fn now() -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid place for the answer
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec * 1_000_000_000 + t.tv_nsec
}

/// One connection. When it is over, everything that belongs to it ends.
#[derive(Default)]
pub struct Out {
    q: Mutex<(VecDeque<Vec<u8>>, usize)>,
    more: Condvar,
    over: AtomicBool,
    pub dropped: AtomicU64,
    pub sent: AtomicU64,
}

impl Out {
    pub fn put(&self, f: Vec<u8>) {
        let mut q = self.q.lock().expect("no panic in here");
        if q.1 + f.len() > MOST {
            self.dropped.fetch_add(1, Relaxed);
            return;
        }
        q.1 += f.len();
        q.0.push_back(f);
        self.more.notify_one();
    }

    pub fn json(&self, kind: u8, v: &Value) {
        self.put(wire::json(kind, now(), v));
    }

    pub fn event(&self, kind: &str, level: &str, text: &str) {
        self.json(wire::EVENT, &json!({"type": kind, "level": level, "text": text}));
    }

    pub fn state(&self, key: &str, v: impl Into<Value>) {
        self.json(wire::STATE, &json!({"key": key, "value": v.into()}));
    }

    /// Everything that waits, in one piece; None when the connection is over.
    pub fn take(&self) -> Option<Vec<u8>> {
        let mut q = self.q.lock().expect("no panic in here");
        while q.0.is_empty() {
            if self.over() {
                return None;
            }
            q = self.more.wait_timeout(q, Duration::from_millis(500)).expect("no panic in here").0;
        }
        let all = q.0.drain(..).flatten().collect::<Vec<u8>>();
        q.1 = 0;
        self.sent.fetch_add(all.len() as u64, Relaxed);
        Some(all)
    }

    pub fn over(&self) -> bool {
        self.over.load(Relaxed)
    }

    pub fn end(&self) {
        self.over.store(true, Relaxed);
        self.more.notify_all();
    }

    /// False when the connection ended meanwhile.
    pub fn sleep(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        while !self.over() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
        false
    }
}
