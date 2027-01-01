# Platform efi-virt-arm64 1.x

Runs an arm64 Linux guest from a disk image (a desktop such as
[ubuntu_26.04_desktop_VM](https://github.com/MothershipOS/ubuntu_26.04_desktop_VM), or a phone OS) on whichever
display it is given: the panel or the external display. The host implements it with crosvm; the VMM is not part of
the contract.

- **Works:** the Ubuntu desktop boots by direct kernel boot and runs with every device below (the state of each
  slot is in its contract).
- **Needs work:**
  - On the panel there is no sound and no display power from the guest yet.
  - Sound is a virtio-snd device played on the external display's audio (DisplayPort), not `mship.audio` handles.
- **Not implemented:** UEFI boot (AAVMF with a persistent variable store); `mship.gnss`, `mship.nfc`, `mship.sensors`
  and `mship.modem` slots.

**Boot:** the VM's own kernel `boot.kernel` (from its package, [vm-packages.md](../vm-packages.md)), booted directly
with the disk `boot.disk`. Kernel parameters: `root=/dev/vda1 rootfstype=ext4 rootwait console=hvc0 <boot.params>` (default
`ro quiet splash`; `boot.params` with its own `root=` replaces the first). No initrd: the guest kernel has its drivers built in.

**Screen:** the display the VM's handles name (a VM's page › Hardware; nothing in `vm.json`): the external display
(`display-ext`) while the VM holds it and a monitor is connected, else the panel (`display`). The guest has one
display at that display's mode: the monitor's preferred mode, or the panel's size and density; it is replaced (a
virtio-gpu display hotplug) when the VM is given the other display or a monitor is plugged or unplugged, and kept
while the VM is shown nowhere. Multi-touch (`mship.touch`, "mship-touch") and a buttons device with the volume and
power keys (`mship.keys`) are always there and get input while the VM holds the panel.

**Devices the guest can rely on:**
| Device | Detail |
|---|---|
| CPUs / memory | one vCPU per host CPU, mirroring its type (capacity, cluster: the guest schedules big.LITTLE); the pool's RAM, lent through a virtio-balloon (page reporting on). Optional caps: `resources.cpus` (the fastest CPUs kept), `resources.memory_mb` |
| disk | one virtio-blk device = `boot.disk` (discard supported) |
| GPU / display | virtio-gpu with 3D (`mship.gpu`; context types `drm` native context for the guest's Mesa, `virgl`/`virgl2` for the 2D boot splash and console, `cross-domain`), `mship.display`: no display until the VM holds one, then one at its mode (virtio-gpu display hotplug; replaced as the VM's display changes) |
| battery | `mship.battery`: one goldfish battery (device tree `google,goldfish-battery`); the guest kernel's `goldfish_battery` driver gives the power_supply devices `battery` and `ac` |
| USB | `mship.usb`: crosvm's xHCI; keyboard and mouse are the monitor's or dock's USB devices |
| video decode | the host's hardware decoder as a V4L2 device through virtio-media |
| cameras | `mship.camera`: virtio-media devices after the decoder's |
| network | one virtio-net card (`internet`, `crates/mship-core/src/vmnet.rs`): blank (no carrier) until the VM holds the shared internet (`mship.net-shared`: DHCP, NAT out of the phone's uplink) |
| vsock | one vsock device; the host allocates the CID; `mship.power` on host port 7720 |
| vibration | with the `vibrator` slot, on a phone with a motor: `mship.vibrator`, a virtio-input device |
| clock | PL030 real-time clock; with the slot `mship.alarm` a PL031, whose alarm wakes the guest (its kernel needs `CONFIG_RTC_DRV_PL031`) |
| console | virtio-console `hvc0` (the host keeps it as `serial.log`) |

**History:** 1.0 (2026.1) initial.

**Debugging:** `vm.json` `"env": {"NAME": "value"}` sets variables for the launcher, crosvm and the presenter
(e.g. `MSHIP_VM_DISPLAY_STATS=1`: per-second frame/flip/copy statistics in `display.log`; `MSHIP_VM_SOUND=0`,
`MSHIP_VM_VIDEO=0` leave out sound or the decoder).
