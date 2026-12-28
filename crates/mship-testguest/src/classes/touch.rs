//! mship.touch, the guest side of its tests: `touch.start` opens the touchscreen, `touch.take` returns its events.

pub mod evdev;

use serde_json::Value;

static READER: evdev::Reader = evdev::Reader::new();

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        // by name; else any multi-touch device, so that a wrong name is one failure and not all of them
        "start" => READER.start("touchscreen", |i| i.abs.contains_key(&0x35).then_some(1 + u32::from(i.name == "mship-touch"))),
        "take" => READER.take(args),
        _ => Err(format!("touch.{command}: not a command")),
    }
}
