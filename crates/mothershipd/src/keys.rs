//! What keys ask of the home screen (Topic::Keys): each a count, which goes up by one each time.

use std::sync::Mutex;

use mship_core::api::Topic;
use serde_json::{Map, Value, json};

use crate::hub::Hub;

/// the power key, held
pub const MENU: &str = "power_menu";
/// the home key, held, while something lies over the home screen
pub const HOME: &str = "home";

static COUNTS: Mutex<[(&str, u64); 2]> = Mutex::new([(MENU, 0), (HOME, 0)]);

/// Once more (nothing: as they are).
pub fn say(hub: &Hub, key: &str) {
    let mut c = COUNTS.lock().unwrap();
    for (k, n) in c.iter_mut().filter(|(k, _)| *k == key) {
        *n += 1;
        println!("keys: {k}");
    }
    hub.set(Topic::Keys, Value::Object(c.iter().map(|(k, n)| (k.to_string(), json!(n))).collect::<Map<_, _>>()));
}
