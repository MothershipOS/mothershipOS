# host/: upstream software the host builds

The host's own programs are the Rust crates in `crates/`; their units, udev rules and configuration are the
`dist/rootfs/` overlay. `host/` holds the pinned upstream sources (`source.json`: git revision or crate version,
sha256) and mothershipOS's patches for the C/C++/Rust projects the phone runs. `./build` builds them into the
images (`yocto/meta-mothership`).

| Dir | Recipe | Installs to | What |
|---|---|---|---|
| `gpu/` | `crosvm`, `virglrenderer-mship`, `minigbm-mship` | `/opt/mship-gpu/bin/crosvm`, `/opt/mship-gpu/lib/libvirglrenderer.so.1` | the VMM: crosvm with virglrenderer (DRM native context for msm) and a static minigbm. Patches: PSCI system suspend (`vm.sleep` to mothershipd), xHCI events while halted, an aarch64 power button (`crosvm powerbtn`), battery and display power plumbing; rutabaga_gfx and virtio-media fixes |
| `vm-sound/` | `vhost-device-sound` | `/usr/local/bin/vhost-device-sound` | the VMs' sound backend (PipeWire) |

## The programs (crates/)

| Crate | On the phone | What |
|---|---|---|
| `mothershipd` | `/usr/local/sbin/mothershipd` + `mothershipd.service` | the host daemon, owner of the live state: VMs, the handle registry and hardware handover, mship.power votes, VM sleep/wake and display power, CPU guard, host status and settings; API and events on `/run/mothership/mothershipd.sock` |
| `mship-screen` | `/usr/local/sbin/mship-screen` + `mship-screen.service` | has the displays (DRM master) and lends each one as a DRM lease to the home screen or a VM's presenter |
| `mship` | `/usr/local/bin/mship` | command line client of mothershipd (VMs, handover, screen, power) and screenshots |
| `mship-shell` | `/usr/local/bin/mship-shell` | the touch UI (GTK 4 + libadwaita) |
| `mship-home` | `/usr/local/bin/mship-home` | the home screen in liquid glass (Skia on the GPU): draws on its lease, reads touch and keyboard itself, with its own on-screen keyboard, terminal and screen timeout |
| `mship-launch` | `/usr/local/bin/mship-launch` | runs a VM (crosvm) and its helpers from its `vm.json`, relays its console slots to the device services for the VM's whole life; stop: the guest's power button, then `crosvm stop` |
| `mship-presenter` | `/usr/local/bin/mship-presenter` | a VM on a display through a DRM lease, zero-copy page flips, follows the guest's display power |
| `mship-inputd` | `/usr/local/bin/mship-inputd` | lends the touchscreen and buttons to a VM (virtio-input) |
| `mship-devices` | `mship-audio`, `mship-battery`, `mship-bt-bridge`, `mship-camera`, `mship-gnss`, `mship-modem`, `mship-nfc`, `mship-sensors`, `mship-usb`, `mship-wifi-bridge` (+ services) | the device services: the phone's audio devices, battery, Bluetooth controller, cameras, GNSS receiver, modem, NFC reader, sensors, USB devices and Wi-Fi bands for VMs; each publishes its handles in `/run/mothership/handles/<service>.json` |
| `mship-system` | `/usr/local/sbin/mship-system` | system jobs: VM networking, RTC, time sync, power key re-arm, GPU eviction off, USB gadget/Type-C, boot counter, the swap file, `vm-install` (a VM from its repository or package), `vm-remove` |
| `mship-init` | `/init` of the initramfs | USB dev link, then the images on the data partition (or the RAM host) |
| `mship-dev` | on the PC | developer tools: shell and files over the dev link, installing images, trying a program, proxy, console, EDL, UART monitor, NAS backups |

VM definitions live on the phone in `/var/lib/mothership/vms/<vm>/vm.json` (installed by `mship-system vm-install`,
`docs/vm-packages.md`). Design: `docs/architecture.md`, `docs/hardware-handles.md`.
