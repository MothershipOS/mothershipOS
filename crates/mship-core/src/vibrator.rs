//! mship.vibrator (docs/contracts/mship.vibrator-1.md): what the guest's device looks like and what it sends.

use serde_json::{Value, json};

/// The device's name in the guest: the same on every phone.
pub const NAME: &str = "mship-vibrator";
/// The one event the guest writes: EV_SND with a code no sound has. crosvm passes these to the host as they are; it
/// drops EV_MSC, and Linux's virtio-input has no EV_FF.
pub const EV_SND: u16 = 0x12;
pub const CODE: u16 = 7;
/// The longest vibration of one order; the phone's driver has a limit of its own across orders.
pub const MAX_MS: u16 = 10_000;

/// Vibrate for `ms` with `strength` (0xffff: the most the motor may get), instead of what went before; 0 of either: stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub ms: u16,
    pub strength: u16,
}

impl Order {
    pub const STOP: Self = Self { ms: 0, strength: 0 };

    /// From an event's value, limited. A guest's kernel writes 0 and 1 by itself as it suspends and resumes: both stop.
    pub fn from_value(v: i32) -> Self {
        let (ms, strength) = ((v as u32 >> 16) as u16, v as u16);
        if ms == 0 || strength == 0 { Self::STOP } else { Self { ms: ms.min(MAX_MS), strength } }
    }

    pub fn value(self) -> i32 {
        ((self.ms as u32) << 16 | self.strength as u32) as i32
    }
}

/// crosvm's description of the device.
pub fn config() -> Value {
    json!({
        "name": NAME, "serial_name": NAME,
        "events": [{"event_type": "EV_SND", "event_type_code": EV_SND, "supported_events": {"SND_VIBRATE": CODE}}],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders() {
        let o = Order { ms: 30, strength: 0x8000 };
        assert_eq!(o.value(), 0x001e_8000);
        assert_eq!(Order::from_value(o.value()), o);
        for v in [0, 1, 0xffff, 100 << 16] {
            assert_eq!(Order::from_value(v), Order::STOP, "{v:#x}");
        }
        assert_eq!(Order::from_value(-1), Order { ms: MAX_MS, strength: 0xffff });
    }
}
