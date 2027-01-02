//! The simulated `region.*`, as mship-host's region.rs. The countries and their time zones are tzdata's (`countries.tsv`:
//! code, name, zones; from its iso3166.tab and zone.tab, public domain), so that the lists are as long as on the phone.

use mship_core::api::Op;
use mship_core::status::{Country, RegionConf, RegionStatus};
use serde_json::Value;

use super::{Sim, to};

const COUNTRIES: &str = include_str!("countries.tsv");

#[derive(Debug)]
pub(super) struct Region {
    pub(super) conf: RegionConf,
    timezone: String,
}

impl Region {
    pub(super) fn new() -> Region {
        Region { conf: RegionConf::default(), timezone: "Etc/UTC".into() }
    }

    /// The clock starts at noon UTC, 2027-01-02.
    fn status(&self, now: f64) -> RegionStatus {
        let (ahead, zone) = match self.timezone.as_str() {
            "Europe/London" => (0, "GMT"),
            "Europe/Berlin" | "Europe/Paris" | "Europe/Prague" | "Europe/Vienna" | "Europe/Zurich" => (1, "CET"),
            "America/New_York" => (-5, "EST"),
            "America/Los_Angeles" => (-8, "PST"),
            "Asia/Tokyo" => (9, "JST"),
            _ => (0, "UTC"),
        };
        let s = 12 * 3600 + ahead * 3600 + now as i64;
        let time = format!("2027-01-{:02} {:02}:{:02}:{:02} {zone}", 2 + s.div_euclid(86400), s / 3600 % 24, s / 60 % 60, s % 60);
        RegionStatus { conf: self.conf.clone(), timezone: self.timezone.clone(), wifi_regdom: Some(self.conf.country.clone()), time }
    }
}

/// By name, as mothershipd lists them.
fn countries() -> Vec<Country> {
    let row = |l: &str| {
        let mut f = l.split('\t');
        let (code, name) = (f.next()?.into(), f.next()?.into());
        Some(Country { code, name, zones: f.next()?.split(',').filter(|z| !z.is_empty()).map(String::from).collect() })
    };
    COUNTRIES.lines().filter_map(row).collect()
}

impl Sim {
    pub(super) fn region_op(&mut self, op: Op) -> Result<Value, String> {
        match op {
            Op::RegionStatus => {}
            Op::RegionCountries => return to(countries()),
            Op::RegionCountry { code } => {
                let code = code.to_uppercase();
                if code != "00" && !countries().iter().any(|c| c.code == code) {
                    return Err(format!("unknown country {code}"));
                }
                self.region.conf.country = code;
            }
            Op::RegionTimezone { tz } => {
                if !matches!(tz.as_str(), "Etc/UTC" | "UTC") && !countries().iter().any(|c| c.zones.contains(&tz)) {
                    return Err(format!("unknown time zone {tz}"));
                }
                self.region.timezone = tz;
            }
            Op::RegionClock24 { on } => self.region.conf.clock24 = on,
            _ => return Err("not a request about the region".into()),
        }
        to(self.region.status(self.now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::answers::{ask, of};

    #[test]
    fn every_country_and_time_zone_is_there_and_a_choice_stays() {
        let mut s = Sim::new("3");
        let list: Vec<Country> = of(ask(&mut s, 0.0, Op::RegionCountries).unwrap());
        assert_eq!((list.len(), list.iter().map(|c| c.zones.len()).sum::<usize>()), (249, 418));
        assert!(list.is_sorted_by(|a, b| a.name <= b.name));
        assert!(ask(&mut s, 1.0, Op::RegionCountry { code: "de".into() }).unwrap().is_ok());
        assert!(ask(&mut s, 1.0, Op::RegionTimezone { tz: "Europe/Berlin".into() }).unwrap().is_ok());
        assert!(ask(&mut s, 1.0, Op::RegionClock24 { on: false }).unwrap().is_ok());
        let r: RegionStatus = of(ask(&mut s, 90.0, Op::RegionStatus).unwrap());
        assert_eq!((r.conf.country.as_str(), r.conf.clock24, r.wifi_regdom.as_deref()), ("DE", false, Some("DE")));
        assert_eq!((r.timezone.as_str(), r.time.as_str()), ("Europe/Berlin", "2027-01-02 13:01:30 CET"));
        assert_eq!(ask(&mut s, 91.0, Op::RegionTimezone { tz: "Mars/Olympus".into() }).unwrap(), Err("unknown time zone Mars/Olympus".into()));
        assert_eq!(ask(&mut s, 91.0, Op::RegionCountry { code: "XX".into() }).unwrap(), Err("unknown country XX".into()));
    }
}
