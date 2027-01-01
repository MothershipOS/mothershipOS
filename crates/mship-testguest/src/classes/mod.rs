//! One module per class: `<class>.<command>` goes to its `run`.

use serde_json::Value;

macro_rules! classes {
    ($($m:ident => $class:literal),* $(,)?) => {
        $(pub mod $m;)*
        pub fn run(command: &str, args: &Value) -> Result<Value, String> {
            let (class, cmd) = command.split_once('.').unwrap_or((command, ""));
            match class {
                $($class => $m::run(cmd, args),)*
                _ => Err(format!("{command}: no such class")),
            }
        }
    };
}

classes! {
    display => "display", display_power => "display-power", gpu => "gpu", touch => "touch", keys => "keys",
    audio => "audio", battery => "battery", bt => "bt", camera => "camera", fingerprint => "fingerprint",
    gnss => "gnss", modem => "modem", net_shared => "net-shared", nfc => "nfc", power => "power", alarm => "alarm", sensors => "sensors",
    usb => "usb", vibrator => "vibrator", wifi => "wifi",
}
