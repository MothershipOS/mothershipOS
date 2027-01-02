//! The kernel's side of [`crate::owner`]: the DRM master.
//!
//! Each display has one CRTC and one primary plane as long as something is connected to it, whoever has it: a display that
//! changed its pipe between two borrowers would leave the old one lit and busy. They are the ones the boot logo is on, if there
//! is one.

use std::collections::BTreeMap;
use std::os::fd::OwnedFd;

use drm::control::dumbbuffer::DumbBuffer;
use drm::control::{AtomicCommitFlags, Device as _, LeaseId, Mode, RawResourceHandle, atomic, connector, crtc, framebuffer, plane, property};
use drm::{ClientCapability, Device as _};

use crate::kms::{self, Card, Props, raw};
use crate::note;
use crate::owner::Pipes;

const PLANE_TYPE_PRIMARY: u64 = 1;

struct Pipe {
    conn: connector::Handle,
    crtc: crtc::Handle,
    plane: plane::Handle,
    props: Props,
    mode: Mode,
    blob: u64,
    /// our own picture, and whether it is the note
    own: Option<(DumbBuffer, framebuffer::Handle, bool)>,
}

pub struct Displays {
    card: Card,
    panel: String,
    pipes: BTreeMap<String, Pipe>,
    /// the process before us left pictures of its own on the card
    left: bool,
}

/// An old process's buffers have the lowest numbers, and there were few of them.
const OLD_BUFFERS: u32 = 64;

fn e(what: &str) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// Everything that is in force; not a flip that has to wait for the display.
fn commit(card: &Card, req: atomic::AtomicModeReq) -> std::io::Result<()> {
    card.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req)
}

impl Displays {
    /// `fd`: the card. It is the master by being the first to open it, or still, when it comes from before a restart (`again`).
    pub fn new(fd: OwnedFd, panel: &str, again: bool) -> Result<Displays, String> {
        let card = Card(fd);
        card.set_client_capability(ClientCapability::UniversalPlanes, true).map_err(e("planes"))?;
        card.set_client_capability(ClientCapability::Atomic, true).map_err(e("this display controller has no atomic mode setting"))?;
        card.acquire_master_lock().map_err(e("the displays belong to another program"))?;
        if again {
            // nothing on this descriptor is ours yet. What is on a display stays there: its framebuffer keeps the memory
            for h in (1..=OLD_BUFFERS).filter_map(drm::control::from_u32::<drm::buffer::Handle>) {
                let _ = card.close_buffer(h);
            }
        }
        Ok(Displays { card, panel: panel.into(), pipes: BTreeMap::new(), left: again })
    }

    /// The framebuffers of the process before us, once none of them is on a display (one that goes while it is shown takes the
    /// pipe with it).
    fn clear(&mut self) {
        if !self.left {
            return;
        }
        let (Ok(all), Ok(planes)) = (self.card.resource_handles(), self.card.plane_handles()) else { return };
        let shown: Vec<_> = planes.iter().filter_map(|p| self.card.get_plane(*p).ok()?.framebuffer()).collect();
        let ours = |f: &framebuffer::Handle| self.pipes.values().any(|p| p.own.as_ref().is_some_and(|o| o.1 == *f));
        let old: Vec<_> = all.framebuffers().iter().filter(|f| !ours(f)).collect();
        self.left = old.iter().any(|f| shown.contains(f));
        old.into_iter().filter(|f| !shown.contains(f)).for_each(|f| {
            let _ = self.card.destroy_framebuffer(*f);
        });
    }

    /// A pipe the process before us lit is ours as well, though nobody has asked for it since.
    fn find(&mut self, output: &str) {
        let lit = |c: connector::Info| c.current_encoder().and_then(|x| self.card.get_encoder(x).ok()).and_then(|x| x.crtc()).is_some();
        if !self.pipes.contains_key(output)
            && self.connector(output).is_ok_and(lit)
            && let Err(e) = self.pipe(output)
        {
            println!("{output}: {e}");
        }
    }

    pub fn card(&self) -> &Card {
        &self.card
    }

    fn connector(&self, output: &str) -> Result<connector::Info, String> {
        let all = self.card.resource_handles().map_err(e("the display controller"))?;
        for c in all.connectors() {
            let info = self.card.get_connector(*c, false).map_err(e("a connector"))?;
            if name(&info) == output {
                return Ok(info);
            }
        }
        Err(format!("there is no display {output}"))
    }

    /// Its pipe, chosen when it is first needed.
    fn pipe(&mut self, output: &str) -> Result<&mut Pipe, String> {
        if !self.pipes.contains_key(output) {
            let p = self.choose(output)?;
            println!("{output}: {}x{}@{}, CRTC {}, plane {}", p.mode.size().0, p.mode.size().1, p.mode.vrefresh(), u32::from(p.crtc), u32::from(p.plane));
            self.pipes.insert(output.into(), p);
        }
        self.pipes.get_mut(output).ok_or_else(|| unreachable!())
    }

    fn choose(&self, output: &str) -> Result<Pipe, String> {
        let info = self.connector(output)?;
        if info.modes().is_empty() {
            return Err(format!("{output} has no mode"));
        }
        let all = self.card.resource_handles().map_err(e("the display controller"))?;
        let taken = |c: &crtc::Handle| self.pipes.values().any(|p| p.crtc == *c);
        let lit = info.current_encoder().and_then(|x| self.card.get_encoder(x).ok()).and_then(|x| x.crtc());
        let fits: Vec<_> = info.encoders().iter().filter_map(|x| self.card.get_encoder(*x).ok()).flat_map(|x| all.filter_crtcs(x.possible_crtcs())).collect();
        // (the panel's is kept free for it, should the other display come first)
        let crtc = lit.into_iter().chain(fits.iter().copied()).find(|c| !taken(c) && (output == self.panel || !self.panels(c)))
            .ok_or_else(|| format!("{output}: no display pipe is free"))?;
        let at = all.crtcs().iter().position(|c| *c == crtc).unwrap_or(0);
        let mut primaries = vec![];
        for p in self.card.plane_handles().map_err(e("planes"))? {
            let i = self.card.get_plane(p).map_err(e("a plane"))?;
            let free = !self.pipes.values().any(|x| x.plane == p) && i.crtc().is_none_or(|c| c == crtc);
            if kms::prop(&self.card, p, "type").is_ok_and(|(_, v)| v == PLANE_TYPE_PRIMARY) {
                primaries.push((p, free && all.filter_crtcs(i.possible_crtcs()).contains(&crtc), i.crtc() == Some(crtc)));
            }
        }
        // the one it has, the one that was made for it (they come in the CRTCs' order), any
        let plane = primaries.iter().find(|p| p.2).or_else(|| primaries.get(at).filter(|p| p.1)).or_else(|| primaries.iter().find(|p| p.1))
            .ok_or_else(|| format!("{output}: no plane is free"))?.0;
        let mode = kms::best(info.modes(), None);
        let blob = match self.card.create_property_blob(&mode).map_err(e("its mode"))? {
            property::Value::Blob(b) => b,
            _ => return Err(format!("{output}: its mode")),
        };
        let props = Props::of(&self.card, info.handle(), crtc, plane).map_err(e(output))?;
        Ok(Pipe { conn: info.handle(), crtc, plane, props, mode, blob, own: None })
    }

    /// The CRTC the panel would take, while it has none.
    fn panels(&self, c: &crtc::Handle) -> bool {
        if self.pipes.contains_key(&self.panel) {
            return false;
        }
        let Ok(info) = self.connector(&self.panel) else { return false };
        info.current_encoder().and_then(|x| self.card.get_encoder(x).ok()).and_then(|x| x.crtc()) == Some(*c)
    }

    /// Black, or `text`, on the display.
    fn picture(&mut self, output: &str, text: Option<&str>) -> Result<(), String> {
        self.pipe(output)?;
        let (card, Some(p)) = (&self.card, self.pipes.get_mut(output)) else { return Ok(()) };
        let size = (p.mode.size().0 as u32, p.mode.size().1 as u32);
        if p.own.as_ref().is_none_or(|o| o.2 != text.is_some()) {
            let (mut b, fb) = kms::dumb(card, size).map_err(e("no memory for a picture of ours"))?;
            if let Some(t) = text {
                let pitch = drm::buffer::Buffer::pitch(&b) as usize;
                let mut m = card.map_dumb_buffer(&mut b).map_err(e("a picture of ours"))?;
                note::write(m.as_mut(), (size.0 as usize, size.1 as usize), pitch, t);
            }
            if let Some((old, old_fb, _)) = p.own.replace((b, fb, text.is_some())) {
                // after the new one is on the display: a picture that goes while it is shown takes the pipe with it
                show(card, p)?;
                let _ = card.destroy_framebuffer(old_fb);
                let _ = card.destroy_dumb_buffer(old);
                return Ok(());
            }
        }
        show(card, p)
    }

    fn give_up(&mut self, output: &str) {
        if let Some(p) = self.pipes.remove(output) {
            if let Some((b, fb, _)) = p.own {
                let _ = self.card.destroy_framebuffer(fb);
                let _ = self.card.destroy_dumb_buffer(b);
            }
            let _ = self.card.destroy_property_blob(p.blob);
        }
    }
}

fn name(i: &connector::Info) -> String {
    format!("{}-{}", i.interface().as_str(), i.interface_id())
}

impl Pipes for Displays {
    fn outputs(&mut self) -> Vec<(String, bool)> {
        let Ok(all) = self.card.resource_handles() else { return vec![] };
        let mut out = vec![];
        for c in all.connectors() {
            let Ok(i) = self.card.get_connector(*c, false) else { continue };
            if i.interface() == connector::Interface::Writeback {
                continue;
            }
            let n = name(&i);
            // asked anew: the kernel reads a monitor's modes only then. The panel's never change
            let i = if n == self.panel && !i.modes().is_empty() { i } else { self.card.get_connector(*c, true).unwrap_or(i) };
            let there = i.state() == connector::State::Connected && !i.modes().is_empty();
            // another monitor on the same socket
            if there && self.pipes.get(&n).is_some_and(|p| p.mode != kms::best(i.modes(), None)) {
                println!("{n}: another monitor");
                let _ = self.off(&n);
            }
            out.push((n, there));
        }
        out
    }

    fn lease(&mut self, output: &str) -> Result<(u32, OwnedFd), String> {
        let p = self.pipe(output)?;
        let objects: [RawResourceHandle; 3] = [p.conn.into(), p.crtc.into(), p.plane.into()];
        let (id, fd) = self.card.create_lease(&objects, (libc::O_CLOEXEC | libc::O_NONBLOCK) as u32).map_err(e("no lease"))?;
        Ok((id.get(), fd))
    }

    fn revoke(&mut self, id: u32) {
        // (one whose holder ended is gone already)
        if let Some(id) = LeaseId::new(id) {
            let _ = self.card.revoke_lease(id);
        }
    }

    fn alive(&mut self, id: u32) -> bool {
        self.card.list_lessees().is_ok_and(|l| l.iter().any(|x| x.get() == id))
    }

    fn own(&mut self, output: &str, text: Option<&str>) -> Result<(), String> {
        self.picture(output, text)?;
        self.clear();
        Ok(())
    }

    fn off(&mut self, output: &str) -> Result<(), String> {
        self.find(output);
        let Some(p) = self.pipes.get(output) else { return Ok(()) };
        let mut req = atomic::AtomicModeReq::new();
        req.add_property(p.plane, p.props.fb, raw(0));
        req.add_property(p.plane, p.props.crtc, raw(0));
        req.add_property(p.crtc, p.props.active, raw(0));
        req.add_property(p.crtc, p.props.mode_id, raw(0));
        req.add_property(p.conn, p.props.conn_crtc, raw(0));
        let r = commit(&self.card, req).map_err(e("switching it off"));
        if output != self.panel {
            self.give_up(output);
        }
        r
    }

    fn light(&mut self, output: &str, on: bool) -> Result<(), String> {
        let p = self.pipe(output)?;
        let (crtc, plane, active) = (p.crtc, p.plane, p.props.active);
        if on && self.card.get_plane(plane).is_ok_and(|i| i.framebuffer().is_none()) {
            return self.own(output, None);
        }
        let mut req = atomic::AtomicModeReq::new();
        req.add_property(crtc, active, raw(on as u64));
        match commit(&self.card, req) {
            Ok(()) => Ok(()),
            // its picture can't stay, or can't come back
            Err(x) => {
                println!("{output}: {}: {x}", if on { "on" } else { "off" });
                if on { self.own(output, None) } else { self.off(output) }
            }
        }
    }

    fn lit(&mut self, output: &str) -> bool {
        self.find(output);
        self.pipes.get(output).is_some_and(|p| kms::prop(&self.card, p.crtc, "ACTIVE").is_ok_and(|(_, v)| v == 1))
    }
}

fn show(card: &Card, p: &Pipe) -> Result<(), String> {
    let Some((_, fb, _)) = &p.own else { return Ok(()) };
    let (w, h) = (p.mode.size().0 as u32, p.mode.size().1 as u32);
    let mut req = atomic::AtomicModeReq::new();
    req.add_property(p.crtc, p.props.mode_id, property::Value::Blob(p.blob));
    req.add_property(p.crtc, p.props.active, raw(1));
    req.add_property(p.conn, p.props.conn_crtc, raw(u32::from(p.crtc) as u64));
    p.props.show(&mut req, p.plane, p.crtc, *fb, (w, h), (0, 0, w, h));
    commit(card, req).map_err(e("lighting it"))
}
