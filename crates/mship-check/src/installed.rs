//! Is each VM still what was installed (mship_core::installed)? The same look mothershipd takes before a start.

use mship_core::check::Item;
use mship_core::installed;

use crate::ctx::Vm;
use crate::{Ctx, Found};

pub fn item(c: &Ctx, v: &Vm, name: &str) -> Item {
    let records = c.at(installed::RECORDS);
    let f = match installed::verify_in(&records, &v.path) {
        Ok(()) => {
            let r = installed::load_from(&records, &v.id).unwrap_or_default();
            Found::ok(format!("version {}, {}", r.version, r.digest))
        }
        Err(e) => Found::missing(e),
    };
    Item {
        id: format!("vm.{}.install", v.id),
        area: "run".into(),
        title: format!("{name}: as its package makes it"),
        stops: format!("{name} can't start."),
        need: "the files its package brought, unchanged, and its disks' partitions where the package puts them".into(),
        blocks: f.state == mship_core::check::State::Missing,
        state: f.state,
        // what was found says what helps, too
        fix: String::new(),
        detail: f.detail,
        vms: vec![v.id.clone()],
    }
}
