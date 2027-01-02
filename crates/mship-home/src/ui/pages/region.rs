//! Region and time; Countries and Zones choose one of many.

use mship_core::api::Op;
use mship_core::status::{Country, RegionStatus};
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::{Face, Glass, Item, Layer, Shape};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::wifi::sentence;
use crate::input::{Input, Key};
use crate::sim::Sim;
use crate::ui::{Kind, Wish};
use crate::ui::cards::{GAP, Moves, PAD, RADIUS, Row, Tail, calm, card, card_glass, entry, hair, heading, hero, para, row};
use crate::ui::field::Field;
use crate::ui::kit::{Act, CLEAR, Cx, Fx, Out};
use crate::ui::layout::{self, Line, height, lines};
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

/// the status is asked again after this long (s)
const EVERY: f64 = 4.0;
/// ... and after this long when no answer came
const GIVE_UP: f64 = 20.0;
const WORLD: &str = "World (most restrictive)";
/// the line of work for a country and a time zone: set also when the page is left before mothershipd answers
const LINE_OF_WORK: &str = "region";

fn read<T: DeserializeOwned>(r: Result<Value, String>) -> Result<T, String> {
    r.and_then(|v| serde_json::from_value(v).map_err(|e| format!("the answer makes no sense ({e})")))
}

fn country_name<'a>(countries: &'a [Country], code: &'a str) -> &'a str {
    if code == "00" {
        return WORLD;
    }
    countries.iter().find(|c| c.code == code).map_or(code, |c| &c.name)
}

fn zone_name(zone: &str) -> String {
    zone.replace('_', " ")
}

/// mothershipOS's "2027-01-02 13:01:30 CET" as ("13:01", "2 January 2027, CET").
fn moment(time: &str, clock24: bool) -> Option<(String, String)> {
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let mut words = time.split_whitespace();
    let mut date = words.next()?.split('-');
    let (year, month, day) = (date.next()?, date.next()?.parse::<usize>().ok()?, date.next()?.parse::<u32>().ok()?);
    let mut clock = words.next()?.split(':');
    let (hour, minute) = (clock.next()?.parse::<u32>().ok()?, clock.next()?);
    let zone = words.next().map_or(String::new(), |z| format!(", {z}"));
    let shown = if clock24 { format!("{hour:02}:{minute}") } else { format!("{}:{minute} {}", (hour + 11) % 12 + 1, if hour < 12 { "am" } else { "pm" }) };
    Some((shown, format!("{day} {} {year}{zone}", MONTHS.get(month.checked_sub(1)?)?)))
}

// ------------------------------------------------ the page

#[derive(Debug, Clone, Copy, PartialEq)]
enum What {
    Country,
    Zone,
    Clock,
}

#[derive(Default)]
pub struct Region {
    st: Option<RegionStatus>,
    countries: Vec<Country>,
    /// why the settings can't be read
    lost: Option<String>,
    next: f64,
    /// what this page asked for, to see that it was done
    country: Option<String>,
    zone: Option<String>,
    /// what was chosen, while that is asked
    clock24: Option<bool>,
    /// why something went back
    refused: Option<(What, String)>,
    moves: Moves,
}

impl Region {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Region {
        Region::default()
    }

    fn set_zone(&mut self, zone: &str, fx: &mut Fx) {
        self.zone = Some(zone.into());
        fx.work(LINE_OF_WORK, "zone", Op::RegionTimezone { tz: zone.into() });
    }

    /// The country and the time zone on their way to mothershipd, whichever page chose them.
    fn on_the_way<'a>(cx: &'a Cx) -> (Option<&'a str>, Option<&'a str>) {
        let mut way = (None, None);
        for w in cx.model.work.iter().filter(|w| w.line == LINE_OF_WORK) {
            match &w.op {
                Op::RegionCountry { code } => way.0 = Some(code.as_str()),
                Op::RegionTimezone { tz } => way.1 = Some(tz.as_str()),
                _ => {}
            }
        }
        way
    }

    fn refusal(&self, cx: &Cx, out: &mut Out, at: Rect, what: &[What]) -> f32 {
        let Some((w, why)) = self.refused.as_ref().filter(|r| what.contains(&r.0)) else { return 0.0 };
        para(cx, out, rect(at.x + 8.0, at.y, at.w - 16.0, 0.0), &format!("refused/{w:?}"), why, cx.theme.text.error, 3) + 10.0
    }

    fn time(&mut self, cx: &Cx, out: &mut Out, at: Rect, st: &RegionStatus) -> f32 {
        let clock24 = self.clock24.unwrap_or(st.conf.clock24);
        let (shown, date) = moment(&st.time, clock24).unwrap_or_else(|| (st.time.clone(), String::new()));
        let mut y = at.y;
        y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| hero(cx, out, rect(at.x + 4.0, at.y + 10.0, at.w - 8.0, 0.0), "now", &shown, &date) + 20.0) + GAP;
        let k = self.moves.flag(cx, out, "clock24", clock24);
        let (country, zone_asked) = Self::on_the_way(cx);
        let zone = zone_name(zone_asked.unwrap_or(&st.timezone));
        let changing = country.is_some() || zone_asked.is_some();
        let pick = Act::Go(Place::Zones);
        let toggle = Act::Page("clock24");
        y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| {
            let mut y = at.y;
            let tail = if zone_asked.is_some() { Tail::Busy } else { Tail::Go };
            let r = Row { symbol: "globe", title: "Time zone", sub: &zone, tail, act: (!changing).then_some(&pick), ..Row::default() };
            y += row(cx, out, Rect { y, ..at }, "zone", &r);
            hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
            let sub = if clock24 { "as in 17:30" } else { "as in 5:30 pm" };
            let r = Row { symbol: "clock", title: "24-hour clock", sub, tail: Tail::Switch(k), act: self.clock24.is_none().then_some(&toggle), ..Row::default() };
            y += row(cx, out, Rect { y, ..at }, "clock24", &r);
            y - at.y
        }) + GAP;
        let h = self.refusal(cx, out, rect(at.x, y - 6.0, at.w, 0.0), &[What::Zone, What::Clock]);
        y + h - at.y
    }

    fn place(&self, cx: &Cx, out: &mut Out, at: Rect, st: &RegionStatus) -> f32 {
        let (country, zone) = Self::on_the_way(cx);
        let code = country.unwrap_or(&st.conf.country);
        let name = country_name(&self.countries, code);
        let rules = st.wifi_regdom.as_deref().map_or("unknown", |c| country_name(&self.countries, c));
        let changing = country.is_some() || zone.is_some();
        let pick = Act::Go(Place::Countries);
        let mut y = at.y;
        y += heading(cx, out, at, "Country");
        y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| {
            let mut y = at.y;
            let tail = if country.is_some() { Tail::Busy } else { Tail::Go };
            let r = Row { symbol: "pin", title: "Country or region", sub: name, tail, act: (!changing).then_some(&pick), ..Row::default() };
            y += row(cx, out, Rect { y, ..at }, "country", &r);
            hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
            let r = Row { symbol: "wifi-4", title: "Wi-Fi rules in force", sub: rules, calm: true, ..Row::default() };
            y += row(cx, out, Rect { y, ..at }, "rules", &r);
            y - at.y
        }) + 8.0;
        y += self.refusal(cx, out, rect(at.x, y, at.w, 0.0), &[What::Country]);
        let why = "The country sets which Wi-Fi channels may be used, and how strongly.";
        y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "why", why, cx.theme.text.dim, 3);
        y - at.y
    }
}

impl Page for Region {
    fn title(&self, _cx: &Cx) -> String {
        "Region & time".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let mut y = at.y;
        if let Some(why) = self.lost.clone() {
            let color = Some(cx.theme.text.error);
            y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| {
                row(cx, out, at, "lost", &Row { symbol: "warning", title: "Can't read the settings", sub: &why, sub_lines: 4, color, ..Row::default() })
            }) + GAP;
        }
        let Some(st) = self.st.clone() else {
            if self.lost.is_none() {
                y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| {
                    row(cx, out, at, "reading", &Row { symbol: "globe", title: "Reading…", tail: Tail::Busy, ..Row::default() })
                });
            }
            return y - at.y;
        };
        y += self.time(cx, out, rect(at.x, y, at.w, 0.0), &st);
        y += self.place(cx, out, rect(at.x, y, at.w, 0.0), &st);
        y - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        let Some(st) = &self.st else { return };
        let busy = cx.model.work.iter().any(|w| w.line == LINE_OF_WORK);
        match a {
            Act::Page("clock24") if self.clock24.is_none() => {
                let on = !st.conf.clock24;
                (self.refused, self.clock24) = (None, Some(on));
                fx.ask(Op::RegionClock24 { on }, "clock24");
            }
            // from the pickers
            Act::Of("country", code) if !busy => {
                // a new country brings its first time zone, unless the one that is set is one of its own. Decided now and
                // handed over with the country, so that it is set also when nobody waits for the answer here
                let zones = self.countries.iter().find(|c| c.code == *code).map(|c| &c.zones[..]).unwrap_or_default();
                let zone = zones.first().filter(|_| !zones.contains(&st.timezone)).cloned();
                (self.refused, self.country, self.zone) = (None, Some(code.clone()), None);
                fx.work(LINE_OF_WORK, "country", Op::RegionCountry { code: code.clone() });
                if let Some(z) = zone {
                    self.set_zone(&z, fx);
                }
            }
            Act::Of("zone", zone) if !busy => {
                self.refused = None;
                self.set_zone(zone, fx);
            }
            _ => {}
        }
    }

    fn answer(&mut self, cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        if name == "countries" {
            if let Ok(c) = read(r) {
                self.countries = c;
            }
            return;
        }
        let r = read::<RegionStatus>(r);
        match name {
            "status" => {
                self.next = cx.now + EVERY;
                match r {
                    Ok(st) => (self.st, self.lost) = (Some(st), None),
                    Err(e) => self.lost = Some(e),
                }
            }
            "clock24" => {
                let Some(on) = self.clock24.take() else { return };
                match r {
                    Ok(st) => {
                        if st.conf.clock24 != on {
                            self.refused = Some((What::Clock, "The clock didn't change.".into()));
                        }
                        // the home screen's clock too
                        fx.clock = true;
                        self.st = Some(st);
                    }
                    Err(e) => self.refused = Some((What::Clock, format!("Couldn't change the clock. {}", sentence(&e)))),
                }
            }
            _ => {}
        }
    }

    fn worked(&mut self, _cx: &Cx, line: &str, key: &str, r: &Result<Value, String>, _fx: &mut Fx) -> bool {
        if line != LINE_OF_WORK {
            return false;
        }
        let r = read::<RegionStatus>(r.clone());
        if key == "country" && r.is_err() {
            self.zone = None;
        }
        let (what, asked, name) = match key {
            "country" => (What::Country, self.country.take(), "country"),
            _ => (What::Zone, self.zone.take(), "time zone"),
        };
        // the country's refusal stays when its time zone is refused too
        match r {
            Ok(st) => {
                let is = if what == What::Country { &st.conf.country } else { &st.timezone };
                if asked.is_some_and(|a| a != *is) {
                    self.refused.get_or_insert((what, format!("The {name} didn't change.")));
                }
                self.st = Some(st);
            }
            Err(e) => {
                self.refused.get_or_insert((what, format!("Couldn't change the {name}. {}", sentence(&e))));
            }
        }
        true
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if cx.now >= self.next {
            self.next = cx.now + GIVE_UP;
            if self.countries.is_empty() {
                fx.ask(Op::RegionCountries, "countries");
            }
            fx.ask(Op::RegionStatus, "status");
        }
        Some(self.next)
    }
}

// ------------------------------------------------ the pickers

/// a line of the list
const LINE: f32 = 56.0;
/// a section's heading
const HEAD: f32 = 38.0;
/// a card's margin above and below its lines
const EDGE: f32 = 4.0;
const FIELD: f32 = 54.0;
/// how far below the bar's fade begins the content
const UNDER: f32 = 16.0;

#[derive(Debug, Clone, PartialEq)]
struct Choice {
    key: String,
    label: String,
    /// what the search looks in
    hay: String,
}

struct Section {
    /// "": none
    head: String,
    choices: Vec<Choice>,
}

/// As it is searched: small letters, no accents, `_` as a space.
fn plain(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'ç' => 'c',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'û' | 'ü' => 'u',
            '’' => '\'',
            '_' => ' ',
            c => c,
        })
        .collect()
}

fn choice_of(key: &str, label: String) -> Choice {
    Choice { key: key.into(), hay: plain(&label), label }
}

fn country_list(countries: &[Country]) -> Vec<Section> {
    let mut choices = vec![choice_of("00", WORLD.into())];
    choices.extend(countries.iter().filter(|c| c.code != "00").map(|c| choice_of(&c.code, format!("{} ({})", c.name, c.code))));
    vec![Section { head: String::new(), choices }]
}

/// The country's zones first, then all others; none twice.
fn zone_list(countries: &[Country], country: &str) -> Vec<Section> {
    let own = countries.iter().find(|c| c.code == country);
    let mine = own.map(|c| c.zones.clone()).unwrap_or_default();
    let mut rest: Vec<String> = countries.iter().flat_map(|c| c.zones.iter().cloned()).filter(|z| z != "Etc/UTC" && !mine.contains(z)).collect();
    rest.sort();
    rest.dedup();
    if !mine.iter().any(|z| z == "Etc/UTC") {
        rest.insert(0, "Etc/UTC".into());
    }
    let section = |head: String, zones: &[String]| Section { head, choices: zones.iter().map(|z| choice_of(z, zone_name(z))).collect() };
    match own.filter(|_| !mine.is_empty()) {
        Some(c) => vec![section(format!("In {}", c.name), &mine), section("Everywhere else".into(), &rest)],
        None => vec![section(String::new(), &rest)],
    }
}

/// One of a long list, with a search that stays at the top; only the lines that are seen are drawn.
pub struct Pick {
    what: What,
    countries: Option<Vec<Country>>,
    /// None: not answered; Some(None): it couldn't say what is chosen
    st: Option<Option<RegionStatus>>,
    list: Vec<Section>,
    lost: Option<String>,
    next: f64,
    search: Field,
    focused: bool,
    /// the chosen line is still to be brought into view
    seek: bool,
    /// the search changed: to the top of what it found
    top: bool,
}

impl Pick {
    fn new(what: What) -> Pick {
        let search = Field::new("", 40);
        Pick { what, countries: None, st: None, list: vec![], lost: None, next: 0.0, search, focused: false, seek: true, top: false }
    }

    fn current(&self) -> Option<&str> {
        let st = self.st.as_ref()?.as_ref()?;
        Some(if self.what == What::Country { &st.conf.country } else { &st.timezone })
    }

    fn build(&mut self) {
        let (Some(countries), Some(st)) = (&self.countries, &self.st) else { return };
        if countries.is_empty() {
            return;
        }
        self.list = match self.what {
            What::Country => country_list(countries),
            _ => zone_list(countries, st.as_ref().map_or("00", |s| &s.conf.country)),
        };
    }

    fn unfocus(&mut self, fx: &mut Fx) {
        if std::mem::take(&mut self.focused) {
            fx.wish(Wish::Keyboard(None));
        }
    }

    /// A card with the lines of `shown` from `at.y` on; the glass only as far as it is seen, however long the list is.
    fn section(&self, cx: &Cx, out: &mut Out, at: Rect, shown: &[&Choice]) -> f32 {
        let t = cx.theme;
        let h = shown.len() as f32 * LINE + 2.0 * EDGE;
        let (from, to) = (at.y.max(-2.0 * RADIUS), (at.y + h).min(cx.m.size.y + 2.0 * RADIUS));
        if to <= from {
            return h;
        }
        let shape = Shape { rect: rect(at.x, from, at.w, to - from), radius: RADIUS.min((to - from) / 2.0), tint: CLEAR };
        out.items.push(Item::Glass(Glass { shapes: vec![shape], melt: 0.0, material: card_glass(cx), press: None, fill: None }));
        // only what is on the screen
        let first = ((-at.y - EDGE) / LINE).floor().max(0.0) as usize;
        for (i, c) in shown.iter().enumerate().skip(first) {
            let r = rect(at.x, at.y + EDGE + i as f32 * LINE, at.w, LINE);
            if r.y > cx.m.size.y {
                break;
            }
            if !out.sees(r) {
                continue;
            }
            let act = Act::Of("pick", c.key.clone());
            let chosen = self.current() == Some(c.key.as_str());
            let p = cx.press(&act).map_or(0.0, |p| p.1);
            let tint = if chosen { 0.11 } else { 0.0 } + 0.12 * p;
            if tint > 0.0 {
                out.solid(rect(r.x + 8.0, r.y + 2.0, r.w - 16.0, r.h - 4.0), 18.0, t.text.bright.alpha(tint));
            }
            if i > 0 {
                hair(cx, out, rect(r.x + PAD + 2.0, r.y, r.w - 2.0 * PAD - 2.0, 0.0));
            }
            out.hit(r, false, act);
            let ls = lines(&cx.m, &c.label, vec2(r.x + PAD + 2.0, 0.0), Face::Regular, t.text.body_dot, r.w - 2.0 * PAD - 32.0, 2);
            let y = r.center().y - ls.len() as f32 * height(&cx.m, Face::Regular, t.text.body_dot) / 2.0;
            let ls: Vec<Line> = ls.into_iter().map(|l| Line { pos: l.pos + vec2(0.0, y), ..l }).collect();
            out.lines("pick", &c.key, &ls, if chosen { cx.ink(t.text.bright) } else { calm(t.text.bright) });
            if chosen {
                out.symbol("check", rect(r.right() - PAD - 22.0, r.center().y - 11.0, 22.0, 22.0), t.text.bright, 1.0);
            }
        }
        h
    }

    /// Where the chosen line is below the list's top.
    fn chosen_at(&self) -> Option<f32> {
        let current = self.current()?;
        let mut y = 0.0;
        for s in &self.list {
            y += if s.head.is_empty() { 0.0 } else { HEAD };
            if let Some(i) = s.choices.iter().position(|c| c.key == current) {
                return Some(y + EDGE + i as f32 * LINE);
            }
            y += s.choices.len() as f32 * LINE + 2.0 * EDGE + GAP;
        }
        None
    }

    fn found(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let query = plain(self.search.text().trim());
        let mut y = at.y;
        for s in &self.list {
            let shown: Vec<&Choice> = s.choices.iter().filter(|c| c.hay.contains(&query)).collect();
            if shown.is_empty() {
                continue;
            }
            if !s.head.is_empty() {
                if out.sees(rect(at.x, y, at.w, HEAD)) {
                    heading(cx, out, rect(at.x, y + 6.0, at.w, 0.0), &s.head);
                }
                y += HEAD;
            }
            y += self.section(cx, out, rect(at.x, y, at.w, 0.0), &shown) + GAP;
        }
        if y == at.y {
            y += para(cx, out, rect(at.x + 6.0, y + 8.0, at.w - 12.0, 0.0), "nothing", "Nothing found.", cx.theme.text.dim, 2) + 8.0;
        }
        y - at.y
    }
}

impl Page for Pick {
    fn title(&self, _cx: &Cx) -> String {
        if self.what == What::Country { "Country" } else { "Time zone" }.into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        // where the page's content begins, clear of the fade below the bar: there the search stays
        let rest = layout::page(&cx.m, cx.theme, &self.title(cx), false, UNDER).content;
        let stick = at.y.max(rest);
        let list = at.y + FIELD + 12.0;
        let below = stick + FIELD;
        out.push(Layer { clip: Some(rect(0.0, below, cx.m.size.x, (cx.m.size.y - below).max(0.0))), feather: 10.0, ..Layer::default() });
        let h = if !self.list.is_empty() {
            self.found(cx, out, rect(at.x, list, at.w, 0.0))
        } else {
            let (title, sub) = match &self.lost {
                Some(e) => ("Can't get the list", e.as_str()),
                None if self.countries.as_ref().is_some_and(Vec::is_empty) => ("No list", "mothershipOS knows no countries."),
                None => ("Getting the list…", ""),
            };
            let tail = if self.lost.is_none() && self.countries.is_none() { Tail::Busy } else { Tail::None };
            let color = self.lost.is_some().then_some(cx.theme.text.error);
            card(cx, out, rect(at.x, list, at.w, 0.0), |out, at| {
                row(cx, out, at, "waiting", &Row { symbol: "globe", title, sub, sub_lines: 4, tail, color, ..Row::default() })
            })
        };
        out.pop();
        let hint = if self.what == What::Country { "search countries" } else { "search time zones" };
        entry(cx, out, rect(at.x, stick, at.w, 0.0), "search", &self.search, "search", hint, self.focused, Act::Page("search"));
        // it is always in sight: what is brought into view is decided here
        out.focus = None;
        if std::mem::take(&mut self.top) {
            out.focus = Some(rect(at.x, at.y, at.w, 1.0));
        } else if !self.list.is_empty() && self.current().is_some() && std::mem::take(&mut self.seek) {
            // well above the lower edge, not at it
            if let Some(y) = self.chosen_at().map(|y| list + y).filter(|y| y + LINE > cx.m.size.y - 20.0) {
                out.focus = Some(rect(at.x, y, at.w, LINE + (cx.m.size.y - below) * 0.4));
            }
        }
        FIELD + 12.0 + h
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            Act::Page("search") => {
                self.focused = true;
                fx.wish(Wish::Keyboard(Some(Kind::Text)));
            }
            Act::Of("pick", key) => {
                let what = if self.what == What::Country { "country" } else { "zone" };
                fx.down(Act::Of(what, key.clone()));
                self.unfocus(fx);
                fx.close = true;
            }
            _ => {}
        }
    }

    fn typed(&mut self, _cx: &Cx, i: &Input, fx: &mut Fx) -> bool {
        if !self.focused {
            return false;
        }
        if *i == Input::Key(Key::Enter) {
            self.unfocus(fx);
            return true;
        }
        let before = self.search.text();
        let taken = self.search.input(i);
        self.top |= self.search.text() != before;
        taken
    }

    fn back(&mut self, _cx: &Cx, fx: &mut Fx) -> bool {
        let typing = self.focused;
        self.unfocus(fx);
        typing
    }

    fn answer(&mut self, cx: &Cx, name: &'static str, r: Result<Value, String>, _fx: &mut Fx) {
        match name {
            "countries" => match read(r) {
                Ok(c) => (self.countries, self.lost) = (Some(c), None),
                Err(e) => {
                    self.lost = Some(e);
                    self.next = cx.now + EVERY;
                }
            },
            // without it the list is there all the same, only nothing is marked
            "status" => self.st = Some(read(r).ok()),
            _ => return,
        }
        self.build();
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if self.countries.is_some() && self.st.is_some() {
            return None;
        }
        if cx.now >= self.next {
            self.next = cx.now + GIVE_UP;
            if self.countries.is_none() {
                fx.ask(Op::RegionCountries, "countries");
            }
            fx.ask(Op::RegionStatus, "status");
        }
        Some(self.next)
    }

    fn closed(&mut self, fx: &mut Fx) {
        self.unfocus(fx);
    }
}

pub struct Countries;

impl Countries {
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> Pick {
        Pick::new(What::Country)
    }
}

pub struct Zones;

impl Zones {
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> Pick {
        Pick::new(What::Zone)
    }
}

pub fn shots() -> Vec<Shot> {
    let open = |name| Shot::new(name, Place::Region);
    let picker = |name, place: Place| open(name).then(1.5, Do::Act(Act::Go(place)));
    let search = |name, place, text| picker(name, place).then(3.0, Do::Tap(Act::Page("search"))).then(3.5, Do::Type(text)).end(6.0);
    // far down the list: chosen without a finger
    let austria = |name| picker(name, Place::Countries).then(3.5, Do::Act(Act::Of("pick", "AT".into()))).end(7.0);
    vec![
        open("page-region"),
        Shot::new("page-countries", Place::Countries),
        Shot::new("page-zones", Place::Zones),
        search("region-countries-search", Place::Countries, "au"),
        search("region-zones-search", Place::Zones, "new y"),
        search("region-nothing-found", Place::Countries, "qq"),
        austria("region-austria"),
        // Austria chosen: the lists bring it into view and its zone comes first
        austria("region-countries-chosen").then(7.0, Do::Act(Act::Go(Place::Countries))),
        austria("region-zones-country").then(7.0, Do::Act(Act::Go(Place::Zones))),
        open("region-errors").sim(Sim::new("errors")).then(1.5, Do::Tap(Act::Page("clock24"))),
        open("region-down").sim(Sim::new("down")),
    ]
}

#[cfg(test)]
mod tests {
    use mship_liquid::scene::Next;

    use super::*;
    use crate::model::Work;
    use crate::ui::tests::{Run, SHORT, targets};

    fn pick(key: &str) -> Act {
        Act::Of("pick", key.into())
    }

    fn polls(r: &Run) -> usize {
        r.asked_for(|o| matches!(o, Op::RegionStatus))
    }

    /// Region open, then this list.
    fn list(scene: &str, place: Place) -> Run {
        let mut r = Run::new(scene);
        r.go(Place::Region);
        r.go(place);
        r
    }

    fn choose(r: &mut Run, place: Place, key: &str) {
        r.go(place);
        r.pass(1.0);
        // far down the list it is not drawn: as if it were tapped
        r.act(pick(key));
        r.pass(2.0);
    }

    fn lines_drawn(r: &Run) -> usize {
        r.app.hits().iter().filter(|h| matches!(h.act, Act::Of("pick", _))).count()
    }

    #[test]
    fn the_time_is_read_from_what_mothershipos_says() {
        assert_eq!(moment("2027-01-02 13:01:30 CET", true), Some(("13:01".into(), "2 January 2027, CET".into())));
        assert_eq!(moment("2027-12-31 00:05:00 +03", false), Some(("12:05 am".into(), "31 December 2027, +03".into())));
        assert_eq!(moment("2027-01-02 12:00:00 UTC", false).unwrap().0, "12:00 pm");
        assert_eq!(moment("soon", true), None);
    }

    #[test]
    fn it_shows_the_settings_and_asks_again_only_while_seen() {
        let mut r = Run::open(Place::Region);
        assert!(r.says("12:00") && r.says("January 2027") && r.says("Etc/UTC") && r.says("World") && r.says("channels"), "{:?}", r.texts());
        targets(&r, "region");
        let n = polls(&r);
        r.pass(12.0);
        assert!((2..=4).contains(&(polls(&r) - n)));
        assert_eq!(r.asked_for(|o| matches!(o, Op::RegionCountries)), 1);
        assert!(matches!(r.pass(0.05).next, Next::At(t) if t - r.now > 0.5));
        r.act(Act::Show("pixelos".into()));
        r.pass(0.5);
        let n = polls(&r);
        r.pass(2.0);
        assert_eq!(polls(&r), n);
    }

    #[test]
    fn the_clock_switch_sends_its_value_and_the_home_screen_learns_it() {
        let mut r = Run::open(Place::Region);
        r.tap(Act::Page("clock24"));
        r.pass(1.0);
        assert!(r.sent().contains(&Op::RegionClock24 { on: false }) && r.says("12:00 pm") && !r.app.model.status.clock24);
        r.tap(Act::Page("clock24"));
        r.pass(1.0);
        assert!(r.sent().contains(&Op::RegionClock24 { on: true }) && r.app.model.status.clock24);
    }

    #[test]
    fn a_country_is_set_and_brings_its_first_time_zone() {
        let mut r = Run::open(Place::Region);
        r.tap(Act::Go(Place::Countries));
        r.pass(1.5);
        r.tap(pick("AL"));
        r.pass(2.0);
        assert_eq!(r.place(), Some(Place::Region));
        assert!(r.sent().contains(&Op::RegionCountry { code: "AL".into() }) && r.sent().contains(&Op::RegionTimezone { tz: "Europe/Tirane".into() }));
        assert!(r.says("Albania") && r.says("Europe/Tirane"), "{:?}", r.texts());
        // a zone that the new country has stays
        choose(&mut r, Place::Countries, "US");
        choose(&mut r, Place::Zones, "America/Los_Angeles");
        let n = r.asked_for(|o| matches!(o, Op::RegionTimezone { .. }));
        choose(&mut r, Place::Countries, "US");
        assert_eq!(r.asked_for(|o| matches!(o, Op::RegionTimezone { .. })), n);
        assert!(r.says("America/Los Angeles"));
        // the world has none
        choose(&mut r, Place::Countries, "00");
        assert_eq!(r.asked_for(|o| matches!(o, Op::RegionTimezone { .. })), n);
        assert_eq!(r.place(), Some(Place::Region));
    }

    #[test]
    fn a_country_brings_its_time_zone_also_when_the_page_is_left_before_the_answer() {
        let mut r = Run::new("slow");
        r.go(Place::Region);
        r.pass(8.0);
        r.act(Act::Of("country", "AL".into()));
        r.pass(0.1);
        r.key(Key::Back);
        r.pass(12.0);
        assert!(r.place() != Some(Place::Region));
        assert!(r.sent().contains(&Op::RegionTimezone { tz: "Europe/Tirane".into() }), "{:?}", r.sent());
        r.go(Place::Region);
        r.pass(8.0);
        assert!(r.says("Albania") && r.says("Europe/Tirane"), "{:?}", r.texts());
    }

    #[test]
    fn a_page_opened_again_shows_what_is_still_on_its_way_and_asks_nothing_over_it() {
        let mut r = Run::new("slow");
        r.go(Place::Region);
        r.pass(8.0);
        r.act(Act::Of("country", "AL".into()));
        r.pass(0.1);
        r.key(Key::Back);
        r.pass(0.3);
        r.go(Place::Region);
        r.pass(3.2);
        assert!(!r.has(Act::Go(Place::Countries)) && !r.has(Act::Go(Place::Zones)) && r.says("Albania"), "{:?}", r.texts());
        r.pass(12.0);
        assert!(r.has(Act::Go(Place::Countries)) && r.has(Act::Go(Place::Zones)));
    }

    #[test]
    fn a_refused_change_goes_back_and_says_why() {
        let mut r = Run::open(Place::Region);
        r.act(Act::Of("country", "XX".into()));
        r.pass(1.0);
        assert!(r.says("Unknown country XX") && r.says("World"));
        r.act(Act::Of("zone", "Mars/Olympus".into()));
        r.pass(1.0);
        assert!(r.says("Unknown time") && r.says("Etc/UTC") && r.app.toast.is_none());
        let mut r = Run::new("errors");
        r.go(Place::Region);
        r.tap(Act::Page("clock24"));
        r.pass(1.0);
        assert!(r.says("Couldn't change the clock. Read-only file system.") && !r.says("os error") && r.says("12:00") && !r.says("12:00 pm"), "{:?}", r.texts());
    }

    #[test]
    fn a_refused_country_leaves_the_time_zone_alone_also_when_the_page_is_gone() {
        for leave in [false, true] {
            let mut r = Run::open(Place::Region);
            // one the phone doesn't know, with a zone of its own to come with it
            r.app.hand_over(Work { line: LINE_OF_WORK, key: "country".into(), op: Op::RegionCountry { code: "XX".into() } });
            r.app.hand_over(Work { line: LINE_OF_WORK, key: "zone".into(), op: Op::RegionTimezone { tz: "Asia/Tokyo".into() } });
            if leave {
                r.key(Key::Back);
            }
            r.pass(2.0);
            assert!(!r.sent().iter().any(|o| matches!(o, Op::RegionTimezone { .. })) && r.app.model.work.is_empty(), "{:?}", r.sent());
            assert!(r.says("nknown country"), "{:?}", r.texts());
            r.pass(0.1);
            r.app.hand_over(Work { line: LINE_OF_WORK, key: "zone".into(), op: Op::RegionTimezone { tz: "Asia/Tokyo".into() } });
            r.pass(1.0);
            assert_eq!(r.asked_for(|o| matches!(o, Op::RegionTimezone { .. })), 1, "the line goes on");
        }
    }

    #[test]
    fn the_lists_are_long_but_only_what_is_seen_is_drawn() {
        for (place, last) in [(Place::Countries, "Åland"), (Place::Zones, "Pacific/Wallis")] {
            let mut r = list("3", place.clone());
            assert!((5..25).contains(&lines_drawn(&r)), "{place:?}: {}", lines_drawn(&r));
            let items = r.frame().scene.unwrap().items.len();
            assert!(items < 150, "{items}");
            assert!(r.app.scroll().max > 13000.0, "{}", r.app.scroll().max);
            targets(&r, "the list");
            let s = r.app.scroll();
            s.wheel(s.max);
            r.pass(0.5);
            assert!(r.says(last) && (5..25).contains(&lines_drawn(&r)), "{:?}", r.texts());
            assert!(r.has(Act::Page("search")), "the search stays");
            assert!(r.frame().scene.unwrap().items.len() < 150);
        }
    }

    #[test]
    fn the_search_filters_as_typed_and_finds_without_accents() {
        let mut r = list("3", Place::Countries);
        r.tap(Act::Page("search"));
        assert_eq!(r.app.keyboard(), Some(Kind::Text));
        r.write("aland is");
        assert!(r.says("Åland") && lines_drawn(&r) == 1, "{:?}", r.texts());
        for _ in 0..8 {
            r.key(Key::Backspace);
        }
        r.write("(gb");
        assert!(r.says("(GB)"), "by its code too: {:?}", r.texts());
        r.write("qqq");
        assert!(r.says("Nothing found") && lines_drawn(&r) == 0);
        r.key(Key::Back);
        assert_eq!(r.app.keyboard(), None);
        assert_eq!(r.place(), Some(Place::Countries), "back first puts the keyboard away");
        r.key(Key::Back);
        r.pass(1.0);
        assert_eq!(r.place(), Some(Place::Region));
        let mut r = list("3", Place::Zones);
        r.tap(Act::Page("search"));
        r.write("new york");
        assert!(r.has(pick("America/New_York")) && lines_drawn(&r) == 1);
        r.tap(pick("America/New_York"));
        r.pass(2.0);
        assert!(r.sent().contains(&Op::RegionTimezone { tz: "America/New_York".into() }) && r.says("America/New York"));
    }

    #[test]
    fn a_search_after_scrolling_starts_at_its_top_with_the_keyboard_open() {
        let mut r = list("3", Place::Zones);
        r.tap(Act::Page("search"));
        r.screen = SHORT;
        r.pass(0.5);
        r.app.scroll().wheel(5000.0);
        r.pass(0.5);
        r.write("europe");
        r.pass(1.5);
        assert!(r.has(pick("Europe/Amsterdam")) || r.has(pick("Europe/Andorra")), "{:?}", r.texts());
    }

    #[test]
    fn the_chosen_one_is_brought_into_view_and_zones_of_the_country_come_first() {
        let mut r = Run::open(Place::Region);
        r.act(Act::Of("country", "ZA".into()));
        r.pass(2.0);
        r.go(Place::Countries);
        r.pass(2.0);
        let room = r.app.metrics.size.y;
        let y = r.find(&pick("ZA")).expect("in view").rect;
        assert!(y.y > 150.0 && y.bottom() < room - 20.0, "{y:?}");
        r.key(Key::Back);
        r.pass(1.0);
        r.go(Place::Zones);
        assert!(r.says("In South Africa") && r.has(pick("Africa/Johannesburg")) && r.app.scroll().pos == 0.0);
        let first = r.app.hits().iter().find(|h| matches!(h.act, Act::Of("pick", _))).unwrap().act.clone();
        assert_eq!(first, pick("Africa/Johannesburg"));
        let one = Country { code: "ZA".into(), name: "South Africa".into(), zones: vec!["Africa/Johannesburg".into()] };
        let zones = zone_list(&[one], "ZA");
        assert_eq!(zones.iter().flat_map(|s| &s.choices).filter(|c| c.key == "Africa/Johannesburg").count(), 1, "not twice");
    }

    #[test]
    fn without_mothershipd_or_with_it_slow_there_is_a_word() {
        for place in [Place::Region, Place::Countries, Place::Zones] {
            let mut r = Run::new("down");
            r.go(place.clone());
            assert!(r.says("not running") && r.app.toast.is_none(), "{place:?}: {:?}", r.texts());
            let mut r = Run::new("slow");
            r.go(place.clone());
            assert!(r.says("Reading") || r.says("Getting the list"), "{place:?}: {:?}", r.texts());
            r.pass(4.0);
            assert!(!r.says("Reading") && !r.says("Getting the list"));
        }
        // an answer that comes after the list was left
        let mut r = Run::new("slow");
        r.go(Place::Region);
        r.go(Place::Zones);
        r.key(Key::Back);
        r.pass(5.0);
        assert_eq!(r.place(), Some(Place::Region));
    }
}
