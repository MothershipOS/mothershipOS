# mship.touch 1.x

- **Works:** the touchscreen in PixelOS while the `display` group is attached; the device is `mship-touch` at the
  panel's size on every phone (the host's touchscreen found by its capabilities, mship_core::device).
  Double tap to wake in PixelOS, always on.
- **Not verified:** switching the wake gesture (the guest's line, mothershipOS's setting) and the gesture on
  mothershipOS's own screen, on any phone.
- **Not implemented:** PixelOS's own "tap to wake" setting doesn't send the line below; a touch device on `efi-virt-arm64`; its input is the monitor's or dock's USB devices
  (`mship.usb`).

**Guest view:** one virtio-input device of type multi-touch, named `mship-touch`.
- `ABS_MT_SLOT`, `ABS_MT_TRACKING_ID`, `ABS_MT_POSITION_X` in `0 … width-1`, `ABS_MT_POSITION_Y` in
  `0 … height-1`, `BTN_TOUCH`. Protocol type B. Coordinates are display pixels of `mship.display` (same
  orientation, no scaling left to the guest).
- Events: `EV_SYN`, `EV_KEY`, `EV_ABS` only.

**Caps:** `width`, `height`, `max_contacts` (nio: 1080, 2520, 10); since 1.1 `wake_gestures`, a list: what the
touchscreen reports while the panel is off. Names: `double-tap` (two taps anywhere). Empty: none. A guest ignores names
it doesn't know.

**Wake gestures (1.1, optional):** while the `display` group is attached and the guest has its screen off
(`mship.display-power`), a gesture reaches it as one `KEY_WAKEUP` press and release on `mship.keys`, never as a touch.
On until the guest says otherwise. The guest says which it wants in a line on its kernel console (`cuttlefish-arm64`:
hvc0, written to `/dev/kmsg` at level 4), at any time, the last one counts:

    MSHIP_TOUCH_WAKE_GESTURES double-tap
    MSHIP_TOUCH_WAKE_GESTURES none

A gesture wakes a suspended VM and, if the handle's `wake` says so, the phone
([hardware-handles.md §2c](../hardware-handles.md#2c-what-wakes-the-phone)); touches don't.

Names are separated by spaces; the host ignores those it doesn't know. A gesture turned off isn't delivered from then on;
what the touchscreen kept powered for it goes off when the screen next turns off. The wish holds until the VM stops.
A guest that never writes the line (1.0) gets the gesture. Whoever has the display decides: mothershipOS's own setting is
for its own screen only.

**Attached:** every contact that starts after the attach reaches the guest. A finger already on the panel at
attach time is not delivered until it lifts.
**Release (any reason):** every active contact is **cancelled**, never lifted as if completed: for each slot
`ABS_MT_TOOL_TYPE = MT_TOOL_PALM` and `SYN_REPORT`, then `ABS_MT_TRACKING_ID -1`, `BTN_TOUCH 0`, `SYN_REPORT`.
Android turns this into `ACTION_CANCEL` and libinput ignores palms, so no tap, swipe or long-press
completes. The device therefore also reports `ABS_MT_TOOL_TYPE` (`MT_TOOL_FINGER`, `MT_TOOL_PALM`).
**Empty:** no events.

**History:** 1.0 (2026.1) initial. 1.1 (2026.1) `wake_gestures`, the guest's line.
