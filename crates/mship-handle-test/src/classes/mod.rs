//! One module per class; each lists its cases.

use crate::Case;

macro_rules! classes {
    ($($m:ident => $class:literal),* $(,)?) => {
        $(pub mod $m;)*
        /// Every class with its cases, in the order they run.
        pub fn all() -> Vec<(&'static str, Vec<Case>)> {
            vec![$(($class, $m::cases())),*]
        }
    };
}

classes! {
    display => "display", display_power => "display-power", gpu => "gpu", touch => "touch", keys => "keys",
    audio => "audio", battery => "battery", bt => "bt", camera => "camera", fingerprint => "fingerprint",
    gnss => "gnss", modem => "modem", net_shared => "net-shared", nfc => "nfc", power => "power", alarm => "alarm", sensors => "sensors",
    usb => "usb", vibrator => "vibrator", wifi => "wifi",
}
