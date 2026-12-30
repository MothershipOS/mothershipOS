//! A simulated NFC chip for the tests: as strict as a real one about its state, and it remembers what it was told.

use std::collections::VecDeque;

#[derive(PartialEq, Debug, Clone, Copy)]
pub enum State {
    Off,
    Reset,
    Idle,
    Polling,
    Select,
    Active,
}

pub struct Sim {
    pub version: u8,
    pub state: State,
    /// every packet it got since it was made
    pub seen: Vec<Vec<u8>>,
    /// answers nothing
    pub dead: bool,
    /// refuses this command (gid, oid)
    pub refuses: Option<(u8, u8)>,
    pub out: VecDeque<Vec<u8>>,
}

/// An NTAG as INTF_ACTIVATED reports it: `protocol` 2 (T2T), 4 (ISO-DEP), 0x80 (MIFARE Classic as NXP says it)
pub fn activated(id: u8, interface: u8, protocol: u8) -> Vec<u8> {
    let mut p = vec![id, interface, protocol, 0, 255, 1, 9, 0x44, 0, 4, 1, 2, 3, 4, 1, 0, 0, 0, 0, 0];
    if interface == 2 {
        *p.last_mut().unwrap() = 2;
        p.extend([1, 0x80]);
    }
    ntf(1, 5, &p)
}

pub fn found(id: u8, protocol: u8, more: u8) -> Vec<u8> {
    ntf(1, 3, &[id, protocol, 0, 9, 0x44, 0, 4, 1, 2, 3, 4, 1, 0, more])
}

pub fn ntf(gid: u8, oid: u8, b: &[u8]) -> Vec<u8> {
    [&[0x60 | gid, oid, b.len() as u8], b].concat()
}

impl Sim {
    pub fn new(version: u8) -> Self {
        Self { version, state: State::Off, seen: vec![], dead: false, refuses: None, out: VecDeque::new() }
    }

    pub fn power(&mut self, on: bool) {
        self.state = if on { State::Reset } else { State::Off };
        self.out.clear();
    }

    /// A tag comes into the field.
    pub fn tag(&mut self, interface: u8, protocol: u8) {
        assert_eq!(self.state, State::Polling, "nobody looks for tags");
        self.state = State::Active;
        self.out.push_back(activated(1, interface, protocol));
    }

    pub fn told(&self, gid: u8, oid: u8) -> Vec<&[u8]> {
        self.seen.iter().filter(|p| p[0] == 0x20 | gid && p[1] == oid).map(|p| &p[3..]).collect()
    }

    pub fn packet(&mut self, p: &[u8]) {
        assert_ne!(self.state, State::Off, "a packet to a chip without power: {p:02x?}");
        assert_eq!(p.len(), 3 + p[2] as usize, "not one whole packet: {p:02x?}");
        self.seen.push(p.to_vec());
        if self.dead {
            return;
        }
        if p[0] >> 5 == 0 {
            assert_eq!(self.state, State::Active, "data without a tag");
            assert_eq!(p[0], 0, "data on another connection");
            self.out.push_back(ntf(0, 6, &[1, 0, 1]));
            // the tag says it back
            self.out.push_back(p.to_vec());
            return;
        }
        let (gid, oid, b) = (p[0] & 15, p[1], &p[3..]);
        let rsp = |s: &mut Self, b: &[u8]| s.out.push_back([&[0x40 | gid, oid, b.len() as u8], b].concat());
        if self.refuses == Some((gid, oid)) {
            return rsp(self, &[3]);
        }
        match (gid, oid, self.state) {
            (0, 0, _) => {
                self.state = State::Reset;
                if self.version >= 0x20 {
                    rsp(self, &[0]);
                    self.out.push_back(ntf(0, 0, &[2, 0, self.version, 4, 4, 0x61, 1, 0x11, 2]));
                } else {
                    rsp(self, &[0, self.version, 0]);
                }
            }
            (0, 1, State::Reset) => {
                assert_eq!(b.len(), if self.version >= 0x20 { 2 } else { 0 }, "CORE_INIT of the other version");
                self.state = State::Idle;
                rsp(self, &[0, 3, 0x0e, 2, 0, 3, 1, 2, 3, 2, 0x90, 1, 255, 2, 0, 4, 0x51, 0x11, 2]);
            }
            (0, 2, State::Idle) => rsp(self, &[0, 0]),
            (1, 0, State::Idle) => rsp(self, &[0]),
            (1, 3, State::Idle) => {
                self.state = State::Polling;
                rsp(self, &[0]);
            }
            (1, 4, State::Select) => {
                rsp(self, &[0]);
                self.state = State::Active;
                self.out.push_back(activated(b[0], b[2], b[1]));
            }
            (1, 6, State::Polling | State::Select) => {
                self.state = State::Idle;
                rsp(self, &[0]);
            }
            (1, 6, State::Active) => {
                self.state = [State::Idle, State::Select, State::Select, State::Polling][b[0] as usize];
                rsp(self, &[0]);
                self.out.push_back(ntf(1, 6, &[b[0], 0]));
            }
            (1, 16, State::Active) if self.version >= 0x20 => {
                rsp(self, &[0]);
                self.out.push_back(ntf(1, 16, &[0]));
            }
            _ => panic!("the chip was told {p:02x?} while {:?}", self.state),
        }
    }
}
