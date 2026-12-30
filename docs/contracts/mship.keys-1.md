# mship.keys 1.x

- **Works:** volume keys with the `buttons` group, the power key and the `KEY_WAKEUP` press with the `display` group;
  the volume take-back combo.
- **Needs work:**
  - On `efi-virt-arm64` the device is named `mothership buttons`: installed Ubuntu VMs have a udev rule for that name,
    without which a power key press powers the VM off.

**Guest view:** one virtio-input keyboard device named `mship-keys`, reporting only `KEY_VOLUMEUP` (115),
`KEY_VOLUMEDOWN` (114), `KEY_POWER` (116), `KEY_WAKEUP` (143), plus `EV_SYN`.

**Which key when:**
- Volume keys reach the guest while the `buttons` group is attached.
- `KEY_POWER` reaches the guest while the `display` group is attached (the guest owns its screen power, see
  `mship.display-power`).
- When the `display` group is attached, the host sends one `KEY_WAKEUP` press and release; a guest whose display
  is still off 2 s later gets one `KEY_POWER` press and release (an OS that wakes on the power key only).
- A wake gesture of the touchscreen (`mship.touch` 1.1) is one `KEY_WAKEUP` press and release, while the `display`
  group is attached and the guest hasn't turned it off.
- The assist key never reaches the guest: holding it for 3 s is the host's way home (the screen back to
  mothershipOS, or lent to the running VM again).

**Asleep:** a press of the power key, a wake gesture or a volume key, of a group the suspended VM holds, wakes it (`vm.wake`, reason `key`, or
`touch` for the gesture). The event reaches the guest after its resume. Which of them wake the phone itself: `wake` of the handle
([hardware-handles.md §2c](../hardware-handles.md#2c-what-wakes-the-phone)).

**Attach:** keys already held at attach time are not delivered until released.
**Release (any reason):** every key the guest saw pressed gets a release event before anything else, so
autorepeat stops. (Linux key events have no cancel; a release is the defined end.)
**Empty:** no events.

**History:** 1.0 (2026.1) initial.
