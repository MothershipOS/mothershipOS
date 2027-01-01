# mship.vibrator 1.x

The phone's vibration motor. Handle `vibrator:0`, shared: every VM can vibrate at any time, shown or not (a call in a VM in the
background has to be felt); no assignment.

- **Not verified:** all of it on a phone: the drivers of nio and polaris, the service, the guests.
- **Needs work:** clicks are weaker than the stock systems', which drive the motor over its rated voltage for the first
  milliseconds (polaris: up to 3596 mV instead of 2552; nio: waveforms from the vendor's file, with the chip's boost converter).
- **Not implemented:** envelopes with frequencies (Android's PWLE), vibration from a sound's haptic channel, a switch that forbids one
  VM to vibrate, PixelOS 16.

## Guest view
One virtio-input device named `mship-vibrator`. It sends nothing. It takes one event, `EV_SND` (0x12) code 7, then `SYN_REPORT`:

`value = milliseconds << 16 | strength`

- `strength` 0xffff is the most this phone's motor may get, 0 stops it.
- An order takes the place of the guest's last one. Without another one the vibration ends by itself after its time; 0 milliseconds
  stop it at once.
- At most 10 000 ms (`max_ms`): a longer time is cut to that. A longer vibration is more orders, with pauses: the phone's driver has a
  limit of its own on vibration without a pause (nio 10 s, polaris 15 s, as their stock systems).

Any program that may write to the device can do this, on any Linux kernel (`virtio_input`, unpatched), without an agent. `EV_SND`, because
Linux's `virtio_input` carries no force feedback (`EV_FF`); code 7 is no sound of Linux's.

- **Android:** the vibrator HAL writes the orders (PixelOS 17: `device/mothership/mothership_vm/vibrator`). Android makes no input device of it.
- **Linux:** mothershipOS's guest kernel adds `EV_FF` with `FF_RUMBLE` to the device
  (`0003-virtio-input-force-feedback-for-the-vibration-motor.patch` in ubuntu_26.04_desktop_VM), which is what feedbackd, ngfd and `fftest` look
  for. Several programs' effects are added up there.

## Caps
`amplitude` (true: the strength can be chosen), `max_ms` (10000).

## Several VMs
The strengths of VMs that vibrate at the same time are added up, to at most 0xffff. One that stops doesn't stop the other.

## A phone without a motor
The handle says why, and the guest has no such device. PixelOS then says that the phone has no vibrator.

## Stops
When the VM stops, dies or falls asleep, its vibration stops at once. The motor also stops when the phone is suspended or switched off.

## Slot
`"vibrator": {"contract": "mship.vibrator", "version": "1.0", "required": false}`. A VM without it has no such device.

**History:** 1.0 (2026.1) initial.

**Implementation:** the phone's driver is an input device with `FF_RUMBLE` and nothing else (`mship_core::device::vibrator`); it holds the voltage
limit. `mship-inputd` of the VM (`crates/mship-inputd/src/motor.rs`) serves the device to crosvm over `<vm dir>/vibrator.sock`, limits the time and
plays one effect; the kernel's `ff-memless` adds up the VMs' effects. mothershipd tells it with `asleep` when it freezes the VM.
