//! Every full page by name, and the one function that makes it.

use super::page::Page;
use super::pages::*;
use crate::term;

#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    /// the settings' first page
    Phone,
    Performance,
    /// who wants the phone awake, and how fast
    Votes,
    Wifi,
    Bluetooth,
    Ssh,
    Battery,
    Display,
    Region,
    Countries,
    Zones,
    Hardware,
    Check,
    About,
    Store,
    /// ... with this in its search
    StoreSearch(String),
    /// one VM of the store
    StoreVm(String),
    /// what of the phone this VM may use
    VmHardware(String),
    Terminal,
}

impl Place {
    /// The VM without which there is no such page.
    pub fn vm(&self) -> Option<&str> {
        match self {
            Place::VmHardware(id) => Some(id),
            _ => None,
        }
    }

    /// `term`: what the terminal's page shows.
    pub fn page(&self, term: &term::Handle) -> Box<dyn Page> {
        match self {
            Place::Phone => Box::new(phone::Phone::new()),
            Place::Performance => Box::new(performance::Performance::new()),
            Place::Votes => Box::new(performance::Votes::new()),
            Place::Wifi => Box::new(wifi::Wifi::new()),
            Place::Bluetooth => Box::new(bluetooth::Bluetooth::new()),
            Place::Ssh => Box::new(ssh::Ssh::new()),
            Place::Battery => Box::new(battery::Battery::new()),
            Place::Display => Box::new(display::Display::new()),
            Place::Region => Box::new(region::Region::new()),
            Place::Countries => Box::new(region::Countries::new()),
            Place::Zones => Box::new(region::Zones::new()),
            Place::Hardware => Box::new(hardware::Hardware::new()),
            Place::Check => Box::new(check::Check::new()),
            Place::About => Box::new(about::About::new()),
            Place::Store => Box::new(store::Store::new("")),
            Place::StoreSearch(text) => Box::new(store::Store::new(text)),
            Place::StoreVm(id) => Box::new(store::StoreVm::new(id)),
            Place::VmHardware(id) => Box::new(hardware::VmHardware::new(id)),
            Place::Terminal => Box::new(terminal::Terminal::new(term)),
        }
    }
}
