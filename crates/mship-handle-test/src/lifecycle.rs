//! The cases every handle gets, from the handle descriptors (docs/hardware-handles.md §2a): nothing here knows a
//! class. What proves that data flows after each step is the class's own Data case ([`proof`]).

use std::time::{Duration, Instant};

use mship_core::api::{GroupInfo, HandleList};
use mship_core::handle::{Handle, Lend};
use serde_json::Value;

use crate::{Case, Ctx, Level, Outcome, TestVm};

/// handles without a service of their own
const BROKER: &str = "mothershipd";
/// a restarted service has this long to carry the guest's data again
const BACK: Duration = Duration::from_secs(20);

/// Classes whose own Lifecycle cases do the lending, killing and restarting: the generic ones would do harm, as they
/// know no class. (class, why)
const OWN_ONLY: &[(&str, &str)] = &[
    // mship-modem sends AT+CFUN=1 whenever it takes the modem back: with the radio off (flight mode) that transmits.
    // Its service also serves an external modem's files: restarting it resets the modem.
    ("modem", "taking it back switches the radio on; its own cases look first whether it is"),
];

fn own_only(class: &str) -> bool {
    OWN_ONLY.iter().any(|(c, _)| *c == class)
}

/// One thing to run: a class's case, or a generic one (which may answer for several classes at once).
pub struct Job {
    pub level: Level,
    /// (class, case, what a user loses); the outcomes of `run` are in this order
    pub rows: Vec<(String, String, String)>,
    /// one of the class's own cases
    pub own: bool,
    pub limit: Duration,
    pub run: Box<dyn Fn(&mut dyn Ctx) -> Vec<Outcome>>,
}

pub fn limit(l: Level) -> Duration {
    Duration::from_secs(match l {
        Level::Host => 20,
        Level::Data => 60,
        Level::Lifecycle => 180,
    })
}

/// MSHIP_TEST_SOAK=<minutes>: how long a "soak" case watches.
fn soak() -> Duration {
    Duration::from_secs(60 * std::env::var("MSHIP_TEST_SOAK").ok().and_then(|m| m.parse::<u64>().ok()).unwrap_or(0))
}

/// Holds the attachment under test: attaching and detaching its groups does nothing, but says so when it is lost.
struct Held<'a> {
    ctx: &'a mut dyn Ctx,
    groups: Vec<String>,
}

impl Ctx for Held<'_> {
    fn ported(&self, id: &str) -> bool {
        self.ctx.ported(id)
    }
    fn handles(&self, class: &str) -> Vec<Value> {
        self.ctx.handles(class)
    }
    fn guest(&mut self, command: &str, args: Value) -> Result<Value, String> {
        self.ctx.guest(command, args)
    }
    fn attach(&mut self, group: &str) -> Result<(), String> {
        if !self.groups.iter().any(|g| g == group) {
            return self.ctx.attach(group);
        }
        match self.ctx.holder(group)? {
            h if h == self.ctx.vm().name => Ok(()),
            h => Err(format!("{group} was lent to the test VM, and is {h}'s now")),
        }
    }
    fn detach(&mut self, group: &str) -> Result<(), String> {
        if self.groups.iter().any(|g| g == group) { Ok(()) } else { self.ctx.detach(group) }
    }
    fn vm(&self) -> TestVm {
        self.ctx.vm()
    }
    fn holder(&mut self, group: &str) -> Result<String, String> {
        self.ctx.holder(group)
    }
    fn state(&mut self, group: &str) -> Result<mship_core::handle::Report, String> {
        self.ctx.state(group)
    }
    fn host_default(&mut self, group: &str) -> Result<String, String> {
        self.ctx.host_default(group)
    }
    fn restart_service(&mut self, service: &str) -> Result<(), String> {
        self.ctx.restart_service(service)
    }
    fn kill_vm(&mut self) -> Result<(), String> {
        self.ctx.kill_vm()
    }
    fn kill_launcher(&mut self) -> Result<(), String> {
        self.ctx.kill_launcher()
    }
    fn start_vm(&mut self) -> Result<(), String> {
        self.ctx.start_vm()
    }
}

fn fail(what: impl Into<String>, look_at: &str) -> Outcome {
    Outcome::Fail { what: what.into(), look_at: look_at.into() }
}

/// The class's Data cases that can prove `group` works, the best first: those naming the group, then the others.
fn candidates(cases: Vec<Case>, group: &str) -> Vec<Case> {
    let (named, others): (Vec<Case>, Vec<Case>) = cases.into_iter().filter(|c| c.level == Level::Data).partition(|c| !group.is_empty() && c.name.contains(group));
    if named.is_empty() { others } else { named }
}

fn class_cases(class: &str) -> Vec<Case> {
    crate::classes::all().into_iter().find(|(c, _)| *c == class).map(|(_, v)| v).unwrap_or_default()
}

/// Data flows on the attachment there is: the first case that can tell passes. `held`: the groups under test.
fn proof(ctx: &mut dyn Ctx, cases: &[Case], held: &[String]) -> Outcome {
    let mut c = Held { ctx, groups: held.to_vec() };
    let mut other = None;
    for case in cases {
        match (case.run)(&mut c) {
            Outcome::Pass { evidence } => return Outcome::Pass { evidence: format!("{}: {evidence}", case.name) },
            Outcome::Fail { what, look_at } => return Outcome::Fail { what: format!("{}: {what}", case.name), look_at },
            o => other = other.or(Some(o)),
        }
    }
    other.unwrap_or(Outcome::Manual { todo: "no Data case can show it: see this class's own cases".into() })
}

/// `o` with where it happened; Err ends the case with it.
fn step(name: &str, o: Outcome) -> Result<String, Outcome> {
    match o {
        Outcome::Pass { evidence } => Ok(evidence),
        Outcome::Fail { what, look_at } => Err(Outcome::Fail { what: format!("{name}: {what}"), look_at }),
        o => Err(o),
    }
}

fn lent(ctx: &mut dyn Ctx, group: &str) -> Result<(), Outcome> {
    let vm = ctx.vm().name;
    match ctx.holder(group) {
        Ok(h) if h == vm => Ok(()),
        Ok(h) => Err(fail(format!("{group}: expected the test VM to hold it, {h} does"), "journalctl -u mothershipd (handover)")),
        Err(e) => Err(fail(format!("{group}: {e}"), "journalctl -u mothershipd")),
    }
}

/// mothershipd and whoever serves the group say it is the host's again (within `wait`).
fn back(ctx: &mut dyn Ctx, group: &str, wait: Duration) -> Result<String, Outcome> {
    let t = Instant::now();
    loop {
        let r = match ctx.holder(group) {
            Ok(h) if h == "host" => ctx.host_default(group),
            Ok(h) => Err(format!("expected mothershipOS to have it back, {h} still holds it")),
            Err(e) => Err(e),
        };
        match r {
            Ok(e) => return Ok(e),
            Err(e) if t.elapsed() >= wait => return Err(fail(format!("{group}: {e}"), "journalctl -u mothershipd; the group's service (handover, host default: hardware-handles.md §2a)")),
            Err(_) => std::thread::sleep(Duration::from_millis(500)),
        }
    }
}

const HOLD: &str = "journalctl -u mothershipd and the group's service";

/// attach (twice), data; detach (twice), the host's again; attach again, data.
fn again(ctx: &mut dyn Ctx, group: &str, cases: &[Case]) -> Outcome {
    let held = [group.to_string()];
    let r = (|| {
        for n in ["attach", "attach a second time while lent"] {
            ctx.attach(group).map_err(|e| fail(format!("{n}: {e}"), HOLD))?;
            lent(ctx, group)?;
        }
        step("lent", proof(ctx, cases, &held))?;
        for n in ["detach", "detach a second time while the host has it"] {
            ctx.detach(group).map_err(|e| fail(format!("{n}: {e}"), HOLD))?;
        }
        back(ctx, group, Duration::from_secs(5))?;
        ctx.attach(group).map_err(|e| fail(format!("attach again: {e}"), HOLD))?;
        lent(ctx, group)?;
        let e = step("lent again", proof(ctx, cases, &held))?;
        ctx.detach(group).map_err(|e| fail(format!("detach at the end: {e}"), HOLD))?;
        let host = back(ctx, group, Duration::from_secs(5))?;
        Ok(format!("lent again, {e}; then {host}"))
    })();
    let _ = ctx.detach(group);
    r.map_or_else(|o| o, |evidence| Outcome::Pass { evidence })
}

/// A restarted service carries the guest's data again without the VM or the user doing anything. `group`: None for a
/// handle every VM gets.
fn restarted(ctx: &mut dyn Ctx, group: Option<&str>, services: &[String], cases: &[Case]) -> Outcome {
    let held: Vec<String> = group.iter().map(|g| g.to_string()).collect();
    let r = (|| {
        if let Some(g) = group {
            ctx.attach(g).map_err(|e| fail(format!("attach: {e}"), HOLD))?;
        }
        step("before the restart", proof(ctx, cases, &held))?;
        for s in services {
            ctx.restart_service(s).map_err(|e| fail(format!("mship-{s}: {e}"), &format!("systemctl status mship-{s}; journalctl -u mship-{s}")))?;
        }
        let t = Instant::now();
        let e = loop {
            match proof(ctx, cases, &held) {
                // (not offered: the service hasn't said yet what there is)
                Outcome::Fail { .. } | Outcome::NotHere { .. } if t.elapsed() < BACK => std::thread::sleep(Duration::from_secs(1)),
                Outcome::NotHere { why } => return Err(fail(format!("{} s after mship-{} restarted: {why}; it was there before", t.elapsed().as_secs(), services.join(", mship-")), HOLD)),
                o => break step(&format!("{} s after mship-{} restarted", t.elapsed().as_secs(), services.join(", mship-")), o)?,
            }
        };
        if let Some(g) = group {
            lent(ctx, g)?;
            ctx.detach(g).map_err(|e| fail(format!("detach: {e}"), HOLD))?;
            back(ctx, g, Duration::from_secs(5))?;
        }
        Ok(format!("after the restart, {e}"))
    })();
    if let Some(g) = group {
        let _ = ctx.detach(g);
    }
    r.map_or_else(|o| o, |evidence| Outcome::Pass { evidence })
}

/// What a killed VM is checked for: a group, or a handle every VM gets.
struct Target {
    group: Option<String>,
    cases: Vec<Case>,
    absent: Option<String>,
}

/// How often a VM is killed and started: what goes wrong between an end and a start does so only now and then.
const KILLS: usize = 20;

/// Everything lent, the VM's process killed: each group back with the host; the VM started again: each group lent
/// again on its own (assigned groups are), with data.
fn killed(ctx: &mut dyn Ctx, targets: &[Target]) -> Vec<Outcome> {
    let mut out: Vec<Option<Outcome>> = targets.iter().map(|t| t.absent.clone().map(|why| Outcome::NotHere { why })).collect();
    let groups: Vec<(usize, String)> = targets.iter().enumerate().filter(|(_, t)| t.absent.is_none()).filter_map(|(i, t)| Some((i, t.group.clone()?))).collect();
    for (i, g) in &groups {
        if let Err(e) = ctx.attach(g) {
            out[*i] = Some(fail(format!("attach: {e}"), HOLD));
        }
    }
    let whole = |out: Vec<Option<Outcome>>, what: String, at: &str| out.into_iter().map(|o| o.unwrap_or_else(|| fail(what.clone(), at))).collect::<Vec<_>>();
    if let Err(e) = ctx.kill_vm() {
        return whole(out, format!("the VM couldn't be killed: {e}"), "crosvm, mship-launch");
    }
    for (i, g) in &groups {
        if out[*i].is_none()
            && let Err(o) = back(ctx, g, Duration::from_secs(15))
        {
            out[*i] = step("after the VM was killed", o).err();
        }
    }
    for n in 1..=KILLS {
        if let Err(e) = ctx.start_vm() {
            return whole(out, format!("the VM didn't start again after it was killed (time {n} of {KILLS}): {e}"), "journalctl -u mothershipd; the VM's qemu.log and kernel.log");
        }
        // now its launcher, which then can't clean up, now its crosvm
        if n < KILLS && let Err(e) = if n % 2 == 1 { ctx.kill_launcher() } else { ctx.kill_vm() } {
            return whole(out, format!("the VM couldn't be killed (time {} of {KILLS}): {e}", n + 1), "crosvm, mship-launch");
        }
    }
    let held: Vec<String> = groups.iter().map(|g| g.1.clone()).collect();
    // the screen is lent once the VM shows its first picture: an OS draws by itself, this guest when it is told
    if held.iter().any(|g| g == "display")
        && let Err(o) = crate::classes::display::first_picture(ctx)
    {
        for (i, _) in groups.iter().filter(|(_, g)| g == "display") {
            out[*i] = step("the VM started again", o.clone()).err();
        }
    }
    let t = Instant::now();
    for (i, target) in targets.iter().enumerate().filter(|(i, _)| out[*i].is_none()).collect::<Vec<_>>() {
        let r = (|| {
            if let Some(g) = &target.group {
                // lent once the VM shows its first frame
                while let Err(o) = lent(ctx, g) {
                    if t.elapsed() > Duration::from_secs(30) {
                        return Err(step("the VM started again: assigned groups are lent by themselves", o).unwrap_err());
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            step("the VM started again", proof(ctx, &target.cases, &held))
        })();
        out[i] = Some(match r {
            Ok(e) => Outcome::Pass { evidence: format!("back with the host after the kill; lent again at the next start, {e}") },
            Err(o) => o,
        });
    }
    for (_, g) in groups.iter().rev() {
        let _ = ctx.detach(g);
    }
    out.into_iter().map(Option::unwrap).collect()
}

/// The descriptor and, if it has one, the control socket behind it.
fn descriptor(ctx: &mut dyn Ctx, h: &Handle) -> Outcome {
    if let Err(e) = h.check() {
        return fail(e, "the service that publishes it (mship_core::handle)");
    }
    if h.contract != format!("mship.{}", h.class()) && !crate::classes::all().iter().any(|(c, _)| h.contract == format!("mship.{c}")) {
        return fail(format!("{}: contract {} is in no document", h.id, h.contract), "docs/contracts, crates/mship-handle-test/src/classes/mod.rs");
    }
    if !h.present {
        return Outcome::NotHere { why: format!("{}: its service finds no hardware now", h.id) };
    }
    let Some(c) = &h.control else {
        return Outcome::Pass { evidence: format!("{} {} ({})", h.id, h.versions.join(", "), h.summary()) };
    };
    match ctx.service_status(&c.socket) {
        Ok(v) => Outcome::Pass { evidence: format!("{} answers on {}: {}", h.id, c.socket, v.to_string().chars().take(160).collect::<String>()) },
        Err(e) => fail(format!("{}: published, but its service doesn't answer on {}: {e}", h.id, c.socket), "systemctl status and journalctl of the service"),
    }
}

/// The class a handle's contract names (display:dp0 -> display).
fn class(h: &Handle) -> String {
    h.contract.strip_prefix("mship.").unwrap_or(h.class()).to_string()
}

/// The group's class: the handle whose class or contract names the group, else its first.
fn group_class(g: &GroupInfo, l: &HandleList) -> Option<String> {
    let hs: Vec<&Handle> = l.handles.iter().map(|i| &i.handle).filter(|h| g.handles.contains(&h.id)).collect();
    hs.iter().find(|h| g.name.starts_with(h.class())).or(hs.first()).map(|h| class(h))
}

/// Everything to run on this phone: the classes' own cases, the generic ones for each handle and group there is.
/// `monitor`: an external display is plugged in.
pub fn jobs(l: &HandleList, monitor: bool) -> Vec<Job> {
    let own = |level: Level| {
        crate::classes::all().into_iter().flat_map(|(class, cases)| cases.into_iter().map(move |c| (class, c))).filter(move |(_, c)| c.level == level).map(move |(class, c)| Job {
            level,
            rows: vec![(class.into(), c.name.into(), c.what.into())],
            own: true,
            limit: limit(level) + if c.name.contains("soak") { soak() } else { Duration::ZERO },
            run: Box::new(move |ctx| vec![(c.run)(ctx)]),
        })
    };
    let one = |level: Level, class: &str, name: String, what: &str, run: Box<dyn Fn(&mut dyn Ctx) -> Outcome>| Job {
        level,
        rows: vec![(class.to_string(), name, what.to_string())],
        own: false,
        limit: limit(level),
        run: Box::new(move |ctx| vec![run(ctx)]),
    };
    let known = crate::classes::all();
    let mut out: Vec<Job> = vec![];

    for i in &l.handles {
        let (h, c) = (i.handle.clone(), class(&i.handle));
        out.push(one(Level::Host, &c, format!("{}: published as its contract says", h.id), "the hardware can't be given to a VM", Box::new(move |ctx| descriptor(ctx, &h))));
    }
    for (c, _) in known.iter().filter(|(c, _)| !l.handles.iter().any(|i| class(&i.handle) == *c)) {
        let c = c.to_string();
        out.push(one(Level::Host, &c.clone(), "published by a running service".into(), "the hardware can't be given to a VM", Box::new(move |ctx| ctx.unpublished(&c))));
    }
    out.extend(own(Level::Host));

    for (c, _) in known.iter().filter(|(c, _)| l.handles.iter().any(|i| class(&i.handle) == *c)) {
        let c = c.to_string();
        out.push(one(Level::Data, &c.clone(), "its slot is in the VM before anything is lent".into(), "the VM never sees the hardware, whatever is assigned to it",
            Box::new(move |ctx| match ctx.guest("guest.slots", Value::Null) {
                Err(e) => fail(e, "the test VM: qemu.log, kernel.log"),
                Ok(s) if s[&c].is_null() => Outcome::Pass { evidence: "a channel over vsock: there with the VM".into() },
                Ok(s) if s[&c]["present"] == true => Outcome::Pass { evidence: s[&c]["detail"].as_str().unwrap_or_default().into() },
                Ok(s) => fail(format!("the guest has {}", s[&c]["detail"].as_str().unwrap_or("nothing")), "mship-launch's crosvm arguments, the guest kernel's driver"),
            })));
    }
    out.extend(own(Level::Data));
    out.extend(own(Level::Lifecycle));

    let absent = |g: &GroupInfo| {
        if !g.present {
            Some(format!("{}: its service finds no hardware now", g.name))
        } else if g.name == "display-ext" && !monitor {
            Some("no monitor is plugged in".to_string())
        } else {
            None
        }
    };
    let services = |ids: &[String]| {
        let mut v: Vec<String> = l.handles.iter().filter(|i| ids.contains(&i.handle.id) && i.service != BROKER).map(|i| i.service.clone()).collect();
        v.sort();
        v.dedup();
        v
    };
    const TAKES: &str = "hardware taken back and given again stays dead in the VM";
    const RESTARTS: &str = "after a crash or update of its service the hardware stays dead until the VM restarts";
    const KILLED: &str = "after a VM crash the phone doesn't get its hardware back, or the VM doesn't at its next start";
    let mut targets: Vec<(String, String)> = vec![]; // (class, group or "")
    for g in &l.groups {
        let Some(c) = group_class(g, l).filter(|c| !own_only(c)) else { continue };
        let (n, away) = (g.name.clone(), absent(g));
        let (n2, away2, c2) = (n.clone(), away.clone(), c.clone());
        out.push(one(Level::Lifecycle, &c, format!("{n}: attach, detach, attach again, each repeated"), TAKES,
            Box::new(move |ctx| away2.clone().map_or_else(|| again(ctx, &n2, &candidates(class_cases(&c2), &n2)), |why| Outcome::NotHere { why }))));
        let s = services(&g.handles);
        if !s.is_empty() {
            // mothershipd's own groups: restarting it stops every VM (its unit's processes stop with it)
            let (n2, c2) = (n.clone(), c.clone());
            out.push(one(Level::Lifecycle, &c, format!("{n}: its service restarted while lent"), RESTARTS,
                Box::new(move |ctx| away.clone().map_or_else(|| restarted(ctx, Some(&n2), &s, &candidates(class_cases(&c2), &n2)), |why| Outcome::NotHere { why }))));
        }
        targets.push((c, n));
    }
    for i in l.handles.iter().filter(|i| i.handle.lend == Lend::EveryVm && !own_only(&class(&i.handle))) {
        let c = class(&i.handle);
        if i.service != BROKER {
            let (s, c2) = (vec![i.service.clone()], c.clone());
            out.push(one(Level::Lifecycle, &c, format!("{}: its service restarted while the VM runs", i.handle.id), RESTARTS,
                Box::new(move |ctx| restarted(ctx, None, &s, &candidates(class_cases(&c2), "")))));
        }
        if !targets.iter().any(|t| t.0 == c && t.1.is_empty()) {
            targets.push((c, String::new()));
        }
    }
    let rows = targets.iter().map(|(c, g)| {
        (c.clone(), if g.is_empty() { "the VM killed and started again".to_string() } else { format!("{g}: the VM killed and started again") }, KILLED.to_string())
    }).collect();
    let away: Vec<Option<String>> = targets.iter().map(|(_, n)| l.groups.iter().find(|g| g.name == *n).and_then(absent)).collect();
    if !targets.is_empty() {
        let n = targets.len() as u64;
        out.push(Job {
            level: Level::Lifecycle,
            rows,
            own: false,
            limit: Duration::from_secs(120 + 20 * n + 10 * KILLS as u64),
            run: Box::new(move |ctx| {
                let t: Vec<Target> = targets.iter().zip(&away).map(|((c, g), a)| Target {
                    group: (!g.is_empty()).then(|| g.clone()),
                    cases: candidates(class_cases(c), g),
                    absent: a.clone(),
                }).collect();
                killed(ctx, &t)
            }),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestVm;
    use mship_core::api::HandleInfo;
    use mship_core::handle::Direction;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// A phone in memory. What it does wrong is chosen by `fault`.
    #[derive(Default)]
    struct Phone {
        lent: BTreeMap<String, bool>,
        /// assigned to the test VM (kept over a kill)
        assigned: Vec<String>,
        running: bool,
        fault: &'static str,
        attaches: u32,
        restarts: u32,
        flows: bool,
    }

    impl Ctx for Phone {
        fn handles(&self, _: &str) -> Vec<Value> {
            vec![]
        }
        fn guest(&mut self, command: &str, _: Value) -> Result<Value, String> {
            assert_eq!(command, "x.token");
            if !self.running {
                return Err("no VM".into());
            }
            let lent = self.lent.values().any(|l| *l);
            Ok(Value::Bool(lent && self.flows))
        }
        fn attach(&mut self, g: &str) -> Result<(), String> {
            self.attaches += 1;
            self.lent.insert(g.into(), true);
            self.assigned.push(g.into());
            self.flows = !(self.fault == "dead on re-attach" && self.attaches > 2);
            Ok(())
        }
        fn detach(&mut self, g: &str) -> Result<(), String> {
            self.assigned.retain(|a| a != g);
            self.lent.insert(g.into(), self.fault == "never taken back");
            Ok(())
        }
        fn holder(&mut self, g: &str) -> Result<String, String> {
            Ok(if self.lent.get(g) == Some(&true) { self.vm().name } else { "host".into() })
        }
        fn host_default(&mut self, _: &str) -> Result<String, String> {
            if self.fault == "service keeps it" { Err("mship-x still has it lent".into()) } else { Ok("the host's".into()) }
        }
        fn restart_service(&mut self, _: &str) -> Result<(), String> {
            self.restarts += 1;
            self.flows = self.fault != "dead after restart";
            Ok(())
        }
        fn kill_vm(&mut self) -> Result<(), String> {
            self.running = false;
            if self.fault != "kept by a dead VM" {
                self.lent.values_mut().for_each(|l| *l = false);
            }
            Ok(())
        }
        fn start_vm(&mut self) -> Result<(), String> {
            self.running = true;
            for a in &self.assigned {
                self.lent.insert(a.clone(), true);
            }
            self.flows = self.fault != "dead after start";
            Ok(())
        }
    }

    fn token(c: &mut dyn Ctx) -> Outcome {
        if let Err(e) = c.attach("wire") {
            return fail(e, "");
        }
        let r = c.guest("x.token", Value::Null);
        let _ = c.detach("wire");
        if r == Ok(Value::Bool(true)) { Outcome::Pass { evidence: "token 42 came out".into() } } else { fail(format!("{r:?}"), "") }
    }

    fn cases() -> Vec<Case> {
        vec![Case { name: "a token goes through", what: "it", level: Level::Data, run: token }]
    }

    fn phone(fault: &'static str) -> Phone {
        Phone { running: true, fault, flows: true, ..Phone::default() }
    }

    fn what(o: &Outcome) -> String {
        match o {
            Outcome::Fail { what, .. } => what.clone(),
            o => panic!("expected a failure, got {o:?}"),
        }
    }

    #[test]
    fn attach_again() {
        assert!(matches!(again(&mut phone(""), "wire", &cases()), Outcome::Pass { .. }));
        assert!(what(&again(&mut phone("dead on re-attach"), "wire", &cases())).starts_with("lent again: a token goes through"));
        assert!(what(&again(&mut phone("never taken back"), "wire", &cases())).contains("still holds it"));
        assert!(what(&again(&mut phone("service keeps it"), "wire", &cases())).contains("still has it lent"));
    }

    #[test]
    fn a_restarted_service() {
        let s = ["x".to_string()];
        let mut p = phone("");
        assert!(matches!(restarted(&mut p, Some("wire"), &s, &cases()), Outcome::Pass { .. }));
        assert_eq!((p.restarts, p.attaches), (1, 1), "the proof must run on the attachment from before the restart");
        // the service publishes again a moment after its restart
        static ASKED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let late = [Case { name: "n", what: "w", level: Level::Data, run: |_| match ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) {
            1 => Outcome::NotHere { why: "not offered".into() },
            _ => Outcome::Pass { evidence: "there".into() },
        } }];
        assert!(matches!(restarted(&mut phone(""), Some("wire"), &s, &late), Outcome::Pass { .. }));
    }

    #[test]
    fn a_killed_vm() {
        let t = || vec![
            Target { group: Some("wire".into()), cases: cases(), absent: None },
            Target { group: Some("none".into()), cases: cases(), absent: Some("not plugged in".into()) },
        ];
        let o = killed(&mut phone(""), &t());
        assert!(matches!((&o[0], &o[1]), (Outcome::Pass { .. }, Outcome::NotHere { .. })), "{o:?}");
        assert!(what(&killed(&mut phone("dead after start"), &t())[0]).starts_with("the VM started again: a token"));
    }

    #[test]
    fn no_proof_is_no_pass() {
        assert!(matches!(proof(&mut phone(""), &[], &[]), Outcome::Manual { .. }));
        let c = [Case { name: "n", what: "w", level: Level::Data, run: |_| Outcome::Manual { todo: "plug in".into() } }];
        assert_eq!(again(&mut phone(""), "wire", &c), Outcome::Manual { todo: "plug in".into() });
    }

    #[test]
    fn the_case_named_after_the_group_proves_it() {
        let c = |name| Case { name, what: "w", level: Level::Data, run: token };
        let v = candidates(vec![c("speaker: a tone"), c("headset: a tone"), Case { level: Level::Host, ..c("headset caps") }], "headset");
        assert_eq!(v.iter().map(|c| c.name).collect::<Vec<_>>(), ["headset: a tone"]);
        assert_eq!(candidates(vec![c("a"), c("b")], "usb").len(), 2);
    }

    #[test]
    fn every_group_gets_its_cases() {
        let h = |id: &str, contract: &str, group: &str| Handle::new(id, contract, "l", "", Direction::Both, group);
        let info = |service: &str, handle: Handle| HandleInfo { service: service.into(), handle };
        let g = |name: &str, handles: &[&str]| GroupInfo {
            name: name.into(), label: name.into(), icon: String::new(), lend: Lend::WhileRunning, needs_guest: false, summary: String::new(),
            handles: handles.iter().map(|s| s.to_string()).collect(), present: true,
        };
        let l = HandleList {
            handles: vec![
                info("mothershipd", h("display:panel0", "mship.display", "display")),
                info("mothershipd", h("touch:panel0", "mship.touch", "display")),
                info("audio", h("audio:headset", "mship.audio", "headset")),
                info("sensors", h("sensors:0", "mship.sensors", "").every_vm(None)),
                info("modem", h("modem:0", "mship.modem", "cellular")),
            ],
            groups: vec![g("display", &["touch:panel0", "display:panel0"]), g("headset", &["audio:headset"]), g("cellular", &["modem:0"])],
        };
        let j = jobs(&l, false);
        let names = RefCell::new(vec![]);
        for x in j.iter().filter(|x| !x.own && x.level == Level::Lifecycle) {
            names.borrow_mut().extend(x.rows.iter().map(|r| format!("{} {}", r.0, r.1)));
        }
        let n = names.into_inner();
        for want in ["display display: attach", "audio headset: attach", "audio headset: its service restarted", "sensors sensors:0: its service restarted",
                     "display display: the VM killed", "audio headset: the VM killed", "sensors the VM killed"] {
            assert!(n.iter().any(|x| x.starts_with(want)), "{want}: {n:#?}");
        }
        assert!(!n.iter().any(|x| x.starts_with("display display: its service")));
        // taking the modem back switches its radio on: never by a case that doesn't look first
        assert!(!n.iter().any(|x| x.contains("modem") || x.contains("cellular")), "{n:#?}");
        // the hardware this phone lacks is said, once per class
        assert!(j.iter().any(|x| x.level == Level::Host && x.rows[0].0 == "gnss" && x.rows[0].1.starts_with("published by")));
    }
}
