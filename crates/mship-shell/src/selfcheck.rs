//! Self check (Phone › Self check): is everything there to install and run VMs and to give them hardware
//! (mothershipd `check.run`, crates/mship-check). The problems first, by what the user wants to do, each with what it
//! stops and its fix; then what can't be told, what this phone doesn't have, and what is in order, folded. The
//! problems that concern a VM are on its own page too, those of installing in the store ([`notice`]).

use std::rc::Rc;

use adw::prelude::*;
use mship_core::api::Op;
use mship_core::check::{Item, Report, State, TestResult};

use crate::S;
use crate::ui::{Rows, esc, group, page, row};

fn n(count: usize, one: &str, many: &str) -> String {
    if count == 1 { format!("1 {one}") } else { format!("{count} {many}") }
}

/// The page's first line: (icon, its colour, title, subtitle).
fn summary(r: &Report) -> (&'static str, &'static str, String, String) {
    let (missing, blocking) = (r.count(State::Missing), r.blocking().count() + r.failed_tests().count());
    let mut rest = vec![format!("{} in order", r.count(State::Ok))];
    if missing + r.failed_tests().count() > blocking {
        rest.insert(0, n(missing + r.failed_tests().count() - blocking, "smaller thing", "smaller things"));
    }
    if r.count(State::NotHere) > 0 {
        rest.push(format!("{} not on this phone", r.count(State::NotHere)));
    }
    let rest = rest.join(" · ");
    match (blocking, missing) {
        (0, 0) => ("object-select-symbolic", "success", "Everything is there".into(), rest),
        (0, _) => ("dialog-information-symbolic", "warning", "Everything needed is there".into(), rest),
        (b, _) => ("dialog-warning-symbolic", "error", n(b, "thing doesn't work", "things don't work"), rest),
    }
}

fn icon(name: &str, class: &str) -> gtk::Image {
    let i = gtk::Image::from_icon_name(name);
    if !class.is_empty() {
        i.add_css_class(class);
    }
    i
}

/// A fact under an opened row; its text can be selected (to copy a command).
fn fact(title: &str, text: &str) -> adw::ActionRow {
    adw::ActionRow::builder().title(esc(title)).subtitle(esc(text)).subtitle_selectable(true).css_classes(["property"]).build()
}

/// One check: what is wrong and what it stops; opened, what is needed, what was found and the fix.
fn item(i: &Item) -> adw::ExpanderRow {
    let sub = match i.state {
        State::Missing => i.stops.as_str(),
        _ => i.detail.as_str(),
    };
    let r = adw::ExpanderRow::builder().title(esc(&i.title)).subtitle(esc(sub)).build();
    r.add_prefix(&match (i.state, i.blocks) {
        (State::Missing, true) => icon("dialog-warning-symbolic", "error"),
        (State::Missing, false) => icon("dialog-information-symbolic", "warning"),
        (State::Ok, _) => icon("object-select-symbolic", "success"),
        (State::NotHere, _) => icon("action-unavailable-symbolic", "dim"),
        (State::Unknown, _) => icon("dialog-question-symbolic", "dim"),
    });
    if i.state == State::Missing {
        r.add_row(&fact("Found", &i.detail));
    }
    r.add_row(&fact("Needed", &i.need));
    if !matches!(i.state, State::Ok | State::NotHere) && !i.fix.is_empty() {
        r.add_row(&fact("Fix", &i.fix));
    }
    if !i.vms.is_empty() {
        let names: Vec<String> = i.vms.iter().map(|v| crate::vm_name(v)).collect();
        r.add_row(&fact("Matters to", &names.join(", ")));
    }
    r
}

/// The checks of one state, folded: a row per area's check, made when it is opened.
fn folded(rep: &Rc<Report>, state: State, title: &str, sub: &str) -> Option<adw::ExpanderRow> {
    let count = rep.count(state);
    if count == 0 {
        return None;
    }
    let r = adw::ExpanderRow::builder().title(esc(&format!("{title} ({count})"))).subtitle(esc(sub)).build();
    let (rep, done) = (rep.clone(), std::cell::Cell::new(false));
    r.connect_expanded_notify(move |r| {
        if !r.is_expanded() || done.replace(true) {
            return;
        }
        for a in &rep.areas {
            for i in rep.items.iter().filter(|i| i.area == a.id && i.state == state) {
                let x = row(&i.title, &if state == State::Ok { a.title.clone() } else { format!("{} · {}", a.title, i.detail) }, None, false);
                r.add_row(&x);
            }
        }
    });
    Some(r)
}

/// The last hardware tests (mship-handle-test): whether data really goes through each piece of hardware.
fn tests(g: &Rows, rep: &Report) {
    let Some(t) = &rep.tests else {
        g.add(&row("Not run yet", "The checks above only look whether everything is there. These tests send data through each piece of hardware.", None, false));
        return;
    };
    let when = gtk::glib::DateTime::from_unix_local(t.time as i64).ok().and_then(|d| d.format("%-d %B, %H:%M").ok()).unwrap_or_default();
    g.group.set_description(Some(&format!("Run on {when}")));
    let mut v: Vec<_> = t.classes.iter().collect();
    v.sort_by_key(|c| (c.result != TestResult::Fail, c.result != TestResult::Manual, c.class.clone()));
    for c in v {
        let (i, class, word) = match c.result {
            TestResult::Pass => ("object-select-symbolic", "success", "works"),
            TestResult::Fail => ("dialog-warning-symbolic", "error", "fails"),
            TestResult::NotHere => ("action-unavailable-symbolic", "dim", "not on this phone"),
            TestResult::Manual => ("dialog-question-symbolic", "dim", "to be tried by hand"),
            TestResult::Unknown => ("dialog-question-symbolic", "dim", "no result"),
        };
        let title = match c.class.as_str() {
            "display" => "Screen",
            "touch" => "Touchscreen",
            "display-power" => "Screen on and off",
            "gpu" => "Graphics",
            class => rep.areas.iter().find(|a| a.id == area_of(class)).map_or(class, |a| a.title.as_str()),
        };
        let r = row(title, &if c.text.is_empty() { word.to_string() } else { format!("{word}: {}", c.text) }, None, false);
        r.add_prefix(&icon(i, class));
        g.add(&r);
    }
}

/// A contract's class as the check's area.
fn area_of(class: &str) -> &str {
    match class {
        "audio" => "sound",
        "bt" => "bluetooth",
        "modem" => "cellular",
        "gnss" => "location",
        "camera" => "cameras",
        "net-shared" => "internet",
        "keys" => "buttons",
        c => c,
    }
}

pub fn check_page(s: &S) -> adw::NavigationPage {
    let top = Rows::new(group("", ""));
    let again = gtk::Button::builder().icon_name("view-refresh-symbolic").tooltip_text("Check again").build();
    let p = page("Self check", &[&top.group], Some(again.upcast_ref()));
    // the groups after the first: made anew by every run
    let shown: Rc<std::cell::RefCell<Vec<adw::PreferencesGroup>>> = Rc::default();
    let run = {
        let (me, prefs, again) = (Rc::downgrade(s), p.prefs.clone(), again.clone());
        move || {
            let Some(s) = me.upgrade() else { return };
            again.set_sensitive(false);
            top.clear();
            top.add(&row("Checking…", "", Some("content-loading-symbolic"), false));
            let (top, prefs, again, shown) = (top.clone(), prefs.clone(), again.clone(), shown.clone());
            s.broker.get(Op::CheckRun, move |r: Result<Report, String>| {
                again.set_sensitive(true);
                top.clear();
                for g in shown.borrow_mut().drain(..) {
                    prefs.remove(&g);
                }
                let rep = match r {
                    Ok(r) => Rc::new(r),
                    Err(e) => {
                        top.add(&row("The check didn't run", &e, Some("dialog-warning-symbolic"), false));
                        return;
                    }
                };
                let (i, class, title, sub) = summary(&rep);
                let r = row(&title, &sub, None, false);
                r.add_prefix(&icon(i, class));
                top.add(&r);
                let add = |g: adw::PreferencesGroup| {
                    prefs.add(&g);
                    shown.borrow_mut().push(g);
                };
                // where something is blocked comes first
                let mut areas: Vec<_> = rep.areas.iter().map(|a| (a, rep.problems(&a.id))).filter(|(_, p)| !p.is_empty()).collect();
                areas.sort_by_key(|(_, p)| !p[0].blocks);
                for (a, problems) in areas {
                    let g = group(&a.title, "");
                    problems.iter().for_each(|i| g.add(&item(i)));
                    add(g);
                }
                let t = Rows::new(group("Hardware tests", ""));
                tests(&t, &rep);
                add(t.group.clone());
                let g = group("The rest", "");
                for r in [
                    folded(&rep, State::Unknown, "Can't tell", "only trying it shows"),
                    folded(&rep, State::NotHere, "Not on this phone", "nothing to repair"),
                    folded(&rep, State::Ok, "In order", ""),
                ].into_iter().flatten() {
                    g.add(&r);
                }
                add(g);
            });
        }
    };
    run();
    again.connect_clicked(move |_| run());
    p.page
}

/// What the self check says about one VM (its page) or about installing (the store): a row per problem in `rows`,
/// hidden when there is none; a tap opens the self check.
pub fn notice(s: &S, rows: &Rows, vm: Option<&str>) {
    rows.group.set_visible(false);
    let (me, rows, vm) = (Rc::downgrade(s), rows.clone(), vm.map(String::from));
    s.broker.get(Op::CheckRun, move |r: Result<Report, String>| {
        let (Some(s), Ok(rep)) = (me.upgrade(), r) else { return };
        rows.clear();
        // for a VM: also what no VM can run without
        let v: Vec<&Item> = match &vm {
            Some(d) => rep.blocking().filter(|i| i.area == "run" && i.vms.is_empty()).chain(rep.for_vm(d)).collect(),
            None => rep.blocking().filter(|i| i.area == "install").collect(),
        };
        rows.group.set_visible(!v.is_empty());
        for i in v {
            let r = row(&i.title, &i.stops, None, true);
            r.add_prefix(&if i.blocks { icon("dialog-warning-symbolic", "error") } else { icon("dialog-information-symbolic", "warning") });
            let me = Rc::downgrade(&s);
            r.connect_activated(move |_| {
                if let Some(s) = me.upgrade() {
                    s.push(&check_page(&s));
                }
            });
            rows.add(&r);
        }
    });
}
