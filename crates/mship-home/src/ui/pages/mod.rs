//! The full pages, a file each; [`Place`](super::place::Place) names them.

pub mod about;
pub mod battery;
pub mod bluetooth;
pub mod check;
pub mod display;
pub mod hardware;
pub mod performance;
pub mod phone;
pub mod region;
pub mod ssh;
pub mod store;
pub mod terminal;
pub mod wifi;

use super::shots::Shot;

/// Every page's scenes.
pub fn shots() -> Vec<Shot> {
    let all = [about::shots, battery::shots, bluetooth::shots, check::shots, display::shots, hardware::shots, performance::shots, phone::shots, region::shots, ssh::shots, store::shots, terminal::shots, wifi::shots];
    all.iter().flat_map(|f| f()).collect()
}
