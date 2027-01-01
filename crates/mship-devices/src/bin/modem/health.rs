//! Does the modem still answer? One that hangs keeps its services in the name service, and every request to it waits out
//! its timeout.
//!
//! After LIMIT requests in a row without any answer (mship_devices::qrtr::PATIENCE) nothing more is sent, and one probe
//! decides: a harmless question the loop doesn't wait for. An answer, to it or to anything, and all goes on; none within
//! PROBE: the modem is dead, until it says something after all or its services come back. A modem that is only slow (an
//! external one while it starts) answers one of the four.
//!
//! An idle service asks nothing, so it wouldn't notice: `watch` (device.json `modem.watch`, seconds; 0, the default: never)
//! probes when nothing was heard for that long. LIMIT unanswered probes then decide.

use std::os::fd::RawFd;
use std::time::{Duration, Instant};

use mship_devices::qrtr::{PORT_CTRL, Patience, QMI_REQUEST, QmiMsg, Qrtr, qmi_encode};

pub const LIMIT: u32 = 3;
const PROBE: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Verdict {
    /// nothing new
    Same,
    /// send a probe (then `probing`)
    Probe,
    /// it answers again: what failed meanwhile may be tried again
    Back,
    /// it doesn't answer any more
    Dead,
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum State {
    Fine,
    Probing(Instant),
    Dead,
}

/// The decision, without sockets.
pub struct Health {
    state: State,
    heard: Instant,
    watch: Option<Duration>,
}

impl Health {
    pub fn new(watch: u64, now: Instant) -> Self {
        Self { state: State::Fine, heard: now, watch: (watch > 0).then(|| Duration::from_secs(watch)) }
    }

    /// A modem that has just come up (or left) has a clean record.
    pub fn reset(&mut self, now: Instant) {
        (self.state, self.heard) = (State::Fine, now);
    }

    pub fn dead(&self) -> bool {
        self.state == State::Dead
    }

    pub fn probing(&mut self, now: Instant) {
        self.state = State::Probing(now);
    }

    /// `heard`: something came from the modem since the last turn.
    pub fn turn(&mut self, heard: bool, now: Instant, p: &Patience) -> Verdict {
        if heard {
            let was = p.over() || self.dead();
            self.reset(now);
            p.answered();
            return if was { Verdict::Back } else { Verdict::Same };
        }
        match self.state {
            State::Dead => Verdict::Same,
            State::Probing(since) if now.duration_since(since) < PROBE => Verdict::Same,
            State::Probing(_) => {
                let last = p.over();
                p.unanswered();
                if last || p.over() {
                    // requests stay off whatever the count was
                    (0..LIMIT).for_each(|_| p.unanswered());
                    self.state = State::Dead;
                    Verdict::Dead
                } else {
                    Verdict::Probe
                }
            }
            State::Fine if p.over() => Verdict::Probe,
            State::Fine if self.watch.is_some_and(|w| now.duration_since(self.heard) >= w) => Verdict::Probe,
            State::Fine => Verdict::Same,
        }
    }
}

/// A question the loop doesn't wait for: any QMI message in return is a sign of life.
pub struct Probe {
    sock: Qrtr,
    to: (u32, u32),
}

impl Probe {
    pub fn send(to: (u32, u32), msg: u16) -> std::io::Result<Self> {
        let sock = Qrtr::open()?;
        sock.send_to(to.0, to.1, &qmi_encode(QMI_REQUEST, 1, msg, &[]))?;
        Ok(Self { sock, to })
    }

    pub fn fd(&self) -> RawFd {
        self.sock.fd()
    }

    /// Its answer, once there.
    pub fn answer(&self) -> Option<QmiMsg> {
        while let Ok(Some((node, port, data))) = self.sock.recv() {
            if port != PORT_CTRL && (node, port) == self.to {
                return QmiMsg::decode(&data);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patience() -> Patience {
        let p = Patience::new();
        p.limit(LIMIT);
        p
    }

    fn at(t: Instant, s: u64) -> Instant {
        t + Duration::from_secs(s)
    }

    #[test]
    fn a_hung_modem_is_found_and_comes_back() {
        let (p, t) = (patience(), Instant::now());
        let mut h = Health::new(0, t);
        p.unanswered();
        p.unanswered();
        assert_eq!(h.turn(false, at(t, 20), &p), Verdict::Same); // two are nothing
        p.unanswered();
        assert_eq!(h.turn(false, at(t, 30), &p), Verdict::Probe);
        h.probing(at(t, 30));
        assert_eq!(h.turn(false, at(t, 39), &p), Verdict::Same);
        assert_eq!(h.turn(false, at(t, 40), &p), Verdict::Dead);
        assert!(h.dead() && p.over());
        // said once
        assert_eq!(h.turn(false, at(t, 400), &p), Verdict::Same);
        // a late word
        assert_eq!(h.turn(true, at(t, 500), &p), Verdict::Back);
        assert!(!h.dead() && !p.over());
    }

    #[test]
    fn a_slow_modem_is_not_dead() {
        let (p, t) = (patience(), Instant::now());
        let mut h = Health::new(0, t);
        (0..3).for_each(|_| p.unanswered());
        assert_eq!(h.turn(false, at(t, 30), &p), Verdict::Probe);
        h.probing(at(t, 30));
        // the answer is there although the loop was busy for longer than a probe takes
        assert_eq!(h.turn(true, at(t, 100), &p), Verdict::Back);
        assert!(!p.over());
        assert_eq!(h.turn(false, at(t, 101), &p), Verdict::Same);
    }

    #[test]
    fn idle_is_not_silent() {
        let (p, t) = (patience(), Instant::now());
        // not watched: never asked
        assert_eq!(Health::new(0, t).turn(false, at(t, 9999), &p), Verdict::Same);
        let mut h = Health::new(30, t);
        assert_eq!(h.turn(false, at(t, 29), &p), Verdict::Same);
        assert_eq!(h.turn(false, at(t, 30), &p), Verdict::Probe);
        h.probing(at(t, 30));
        assert_eq!(h.turn(true, at(t, 31), &p), Verdict::Same); // nothing had failed
        // three unanswered ones in a row
        for (i, want) in [Verdict::Probe, Verdict::Probe, Verdict::Dead].into_iter().enumerate() {
            h.probing(at(t, 100 + 10 * i as u64));
            assert_eq!(h.turn(false, at(t, 110 + 10 * i as u64), &p), want);
        }
    }
}
