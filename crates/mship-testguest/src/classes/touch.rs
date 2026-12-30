//! mship.touch, the guest side of its tests: `touch.start` opens the touchscreen, `touch.take` returns its events,
//! `touch.gestures` says which wake gestures this guest wants.

pub mod evdev;

use std::io::Write;

use serde_json::{Value, json};

static READER: evdev::Reader = evdev::Reader::new();

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        "gestures" => gestures(args["want"].as_str().ok_or("want?")?),
        // by name; else any multi-touch device, so that a wrong name is one failure and not all of them
        "start" => READER.start("touchscreen", |i| i.abs.contains_key(&0x35).then_some(1 + u32::from(i.name == "mship-touch"))),
        "take" => READER.take(args),
        _ => Err(format!("touch.{command}: not a command")),
    }
}

fn gestures(want: &str) -> Result<Value, String> {
    // level 4, as the contract says: it reaches the console whatever its level
    let line = format!("<4>MSHIP_TOUCH_WAKE_GESTURES {want}\n");
    std::fs::File::options().write(true).open("/dev/kmsg").and_then(|mut f| f.write_all(line.as_bytes())).map_err(|e| format!("/dev/kmsg: {e}"))?;
    Ok(json!({}))
}
