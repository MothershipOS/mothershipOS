//! mship.keys, the guest side of its tests: `keys.start` opens the buttons, `keys.take` returns their events.

use serde_json::Value;

use super::touch::evdev;

static READER: evdev::Reader = evdev::Reader::new();

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        // by name; else the device with a volume and a power key
        "start" => READER.start("buttons device", |i| {
            (i.keys.contains(&115) && i.keys.contains(&116)).then_some(1 + 2 * u32::from(i.name == "mship-keys") + u32::from(i.keys.contains(&143)))
        }),
        "take" => READER.take(args),
        _ => Err(format!("keys.{command}: not a command")),
    }
}
