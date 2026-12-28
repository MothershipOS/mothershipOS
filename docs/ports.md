# Phone ports

mothershipOS has no phone in it. Everything specific to one phone lives in its **port**: a repository of its own, a
submodule in mothershipOS's `devices/<device>/` (`git submodule update --init` fetches them), with the phone's kernel
options and device tree, the boot image, firmware, the phone's files for the host root, and the phone's docs. The
kernel source and patches are mothershipOS's, one for all phones ([kernel/](../kernel/README.md)). At run time mothershipOS finds the phone's parts on the hardware (`mship_core::device`);
the little it can't find comes from the port's `/etc/mothership/device.json`.

| Port | Phone | Boot | State |
|---|---|---|---|
| `nio` ([motorola_nio](https://github.com/MothershipOS/motorola_nio)) | Motorola nio (SM8250) | u-boot in hyp_b, FIT on boot_b, Linux at EL2 | Works, with VMs |
| `polaris` (xiaomi_polaris) | Xiaomi Mi MIX 2S (SDM845) | Xiaomi ABL, Android boot image (`fastboot boot`); two images: a stage-1 bring-up takes EL2 via `give()` and hands over to mothershipOS (`boot.el2`) | RAM host with the panel; no persistent root; EL2 via the stage-1 give() route (merged kernel untested, RAM-boot first) |

## What a phone needs

- **An unlockable bootloader** that boots your own kernel (an Android boot image, or a chain like the nio's).
- **Linux at EL2 for VMs.** mothershipOS's VMs are KVM VMs. Qualcomm phones normally run their hypervisor at EL2 and
  start Linux at EL1. The nio runs u-boot in place of that hypervisor, which only works because that unit doesn't
  enforce secure boot. A phone that enforces secure boot (polaris) can't replace the hyp; instead it ships **two
  images** (`boot.el2`, [below](#port.json)): a Linux stage-1 bring-up prepares the SoC at EL1, takes EL2 with
  `give()`, and hands over to the stage-2 mothershipOS kernel. The entry point it hands over to is **mothershipOS's
  EL2 contract** ([`el2-contract.json`](../el2-contract.json) / [docs/el2-contract.md](el2-contract.md)): mothershipOS
  owns that entry point, every el2 stage follows it. That stage-1 is a **separate external repository**
  (`MothershipOS/sdm845-EL2`, the `el2/sdm845-EL2` submodule), referenced by the port, not part of mothershipOS or the port's own tree. Without
  any EL2 route the host still runs (display, shell, Wi-Fi, Bluetooth) but no VM starts, and Settings › System says so.
- **Upstream (or near upstream) kernel support** for the SoC and board: mothershipOS builds its pinned LTS kernel with
  its patches and the port's options; there's no vendor kernel.
- **A way back** when an image doesn't boot: an A/B slot left stock, `fastboot boot` from RAM, or an EDL kit
  (`mship-dev edl` with the phone's Firehose programmer). Xiaomi's EDL needs an authorised account: on such phones
  only `boot` (and `userdata`) may ever be written.
- **Whether the hyp can be replaced:** `mship-dev edl --info` (EDL mode, read only, no programmer) prints the OEM PK
  hash the boot ROM has fused. All zeros: secure boot not enforced, the nio's route is open. Anything else: the hyp
  must be signed by the OEM, and Linux stays at EL1 unless there's an exploit.

## Building a port

`cargo xtask` and `mship-dev` act on the port named by `MSHIP_PORT` (its folder in `devices/`), default `nio`; the
repository names `motorola_nio` and `xiaomi_polaris` work too:

```
cargo xtask boot-image                         # the nio: target/boot/nio-el2.itb
MSHIP_PORT=polaris cargo xtask boot-image --ignore-handles 'audio:*,camera:all'   # and the others it lacks; target/polaris/boot/polaris-boot.img
MSHIP_PORT=polaris cargo xtask port-firmware   # the root's firmware, fetched and checked
MSHIP_PORT=polaris cargo xtask dist --ignore-handles …   # the release (with the port's rootfs and firmware)
```

The default port builds in `target/` (the paths `mship-dev deploy` and the nio's docs use), every other port in
`target/<device>/`. Complete read-only images: `yocto/build.sh <device>` ([yocto/README](../yocto/README.md)).

Each phone gets its own kernel, built from `kernel/` with `kernel/configs/common.config` plus the port's own options.
An option of the port that contradicts `common.config` stops the build, as does any option that doesn't resolve.

## The port repository

| Path | What |
|---|---|
| `port.json` | what the build needs (below) |
| `handles.json` | what provides each of mothershipOS's handles on this phone ([below](#every-handle-or-no-build)) |
| `handle-results.json` | what the handle tests found on this phone, written by `mship-dev handles` |
| `kernel/configs/<device>-host.config` | the phone's own options, on top of the arm64 defconfig trimmed to Qualcomm and `common.config`; every request is checked after `olddefconfig` (an unmet one fails the build) |
| `kernel/configs/<device>-host.defconfig` | the resolved savedefconfig, for review (a difference is reported, not an error) |
| `kernel/dts/` | board DTS kept outside the kernel tree (the nio's ABL path) |
| `boot/initramfs.json` | busybox (pinned) and the firmware needed before the root: `{path, url or local, sha256}`; `local` is relative to the port's folder |
| `boot/splash.png` | the boot logo (at most 224 colors; mothershipOS's logo unless the port has a reason) |
| `firmware/firmware.json` | optional: `{files: [{path: "lib/firmware/...", url, sha256}]}`, the root's firmware, shipped by `dist`. Proprietary blobs: fetched at build time, never committed, and such a release is not for publishing |
| `rootfs/` | files for the host root, installed after mothershipOS's `dist/rootfs`: `etc/mothership/device.json`, the device services' configs (below), modules-load, modprobe, UCM, WirePlumber rules, workarounds as scripts with their units |
| `yocto/meta-<device>/` | the phone's Yocto layer (its machine) |
| `docs/`, `README.md` | the phone's state per subsystem (Works / Needs work / Broken / Not implemented) |
| `tools/`, `unbrick/` | the phone's own procedures (first contact, EDL layouts), on top of `mship-dev` |

### port.json

```json
{
  "name": "Xiaomi Mi MIX 2S", "soc": "SDM845",
  "kernel": { "fragment": "kernel/configs/polaris-host.config", "defconfig": "kernel/configs/polaris-host.defconfig", "build_host": "polaris-build",
              "modules": ["mship_pdm", "mship_modem_edge", "mship_slpi_edge"] },
  "boot": { "format": "android", "image": "polaris-boot.img", "max_size": 67108864, "...": "..." },
  "firmware": "firmware/firmware.json"
}
```

- `kernel.fragment`, `kernel.defconfig`: the two files above; `kernel.build_host`: the host name in the kernel's
  version string.
- `kernel.modules`: optional, the modules outside the kernel tree this phone gets, each `kernel/drivers/<name>.c` in
  mothershipOS. Only the named ones are built.
- `boot.format: "fit"` (u-boot): `its` (includes `Image`, `initramfs.cpio.gz` and the `dtb` name), `dts` (the board
  DTS, compiled with the port's `boot/` as include path; its Bluetooth address placeholder is replaced from the
  untracked `boot/bd-address`), `dtb`.
- `boot.format: "android"` (the phone's own bootloader): `header_version` (0), `dtb` (an in-tree DTB such as
  `qcom/sdm845-xiaomi-polaris.dtb`, appended to the gzip kernel), `base`, `kernel_offset`, `ramdisk_offset`,
  `tags_offset`, `page_size` (numbers or "0x..." strings), `cmdline`. Take them from the stock boot image.
- `max_size`: the boot partition's size; a larger image fails the build.
- `boot.el2`: optional. **Absent (default): a one-image device**, booted exactly as above — nio is untouched. Present:
  a **two-image device** whose hyp can't be replaced (polaris). A Linux stage-1 bring-up prepares the SoC at EL1, takes
  EL2 with `give()`, then hands over to the stage-2 mothershipOS kernel at the entry point defined by **mothershipOS's
  EL2 contract** ([el2-contract.json](../el2-contract.json)) — `boot.el2` carries only packaging and the device RAM map,
  never the entry-point ABI or load addresses. The stage-1 kernel and the `autolaunch` give() program come from a
  **separate external el2 repository** (`MothershipOS/sdm845-EL2`, the `el2/sdm845-EL2` submodule), not from mothershipOS or the port. Fields:
  `stage1_kernel`, `autolaunch` and optional `splash` (the deploy-artifact basenames that repo's recipes produce, also
  named by `PORT_EL2_DEPENDS` in the machine conf so `mship-boot-image` depends on them), `payload_size` (the window
  size stage-1 loads stage-2 into; its base is the contract's `initrd_base`, overridable with an optional
  `payload_base` only if the RAM map forces it), `reserved` (`[{name, addr, size}]` nodes added
  to the stage-2 dtb's `/reserved-memory`), optional `sha256` (`{basename: hex}` pins for any el2 artifact — the
  build fails on a mismatch, and because `port.json` is in the boot stamp a changed binary then invalidates stale
  handle-test results; pin the prebuilt stage-1 kernel at least), and `package`: `"combined"` nests stage-2 inside
  stage-1 into the one flashable `boot.<ext>` (polaris is A-only, no spare partition); `"separate"` also deploys
  stage-2 as its own `mothershipos.<ext>` artifact. `mship-boot-image` does the nesting (and fails if the kernel's
  in-memory size would reach the dtb load address); `mothership-images`/`flash.json` then records
  whatever boot artifacts result. The merged kernel is untested on polaris (RAM-boot first), and no Yocto build fits on
  the current PC.
- `packages`: optional, for a port that makes its root itself: the file with its list of Ubuntu packages (a script or a
  plain list, relative to the port). `cargo xtask check` compares it with the packages mothershipOS needs
  (`HOST_PACKAGES`, crates/mship-core/src/programs.rs).
- `abl_dtb` (the nio): `cargo xtask abl-dtb`'s board DTS and its captured board facts.

## Every handle, or no build

mothershipOS's `handles.json` lists the [handles](hardware-handles.md) a phone has to provide. What goes on a phone
(`cargo xtask boot-image`, `fit`, `dist`; `yocto/build.sh <device>`) isn't built when the port lacks one. The error
names each missing handle and why. To build anyway, name them for that build; they are then reported as a warning:

```
yocto/build.sh polaris --ignore-handles modem:0,audio:*
MSHIP_PORT=polaris cargo xtask dist --ignore-handles modem:0 --ignore-handles 'audio:*'     # `*`: every handle
MSHIP_IGNORE_HANDLES='modem:0 audio:*'                                                      # the same, for both
```

A handle is there when all of this holds:

- `device.json` `hardware` says `true` for its kind; otherwise its text is the reason shown;
- the port's `handles.json` says what provides it: `"touch:panel0": { "devices": ["syna,rmi4-i2c"] }`. `devices`:
  compatibles, all of them on in the device tree; `driver`: the kernel module, for hardware the device tree doesn't match;
- its service's file is in `/etc/mothership` (audio, cameras, sensors, fingerprint);
- in the Yocto images: those devices are on in the device tree that was built, and this kernel has their drivers.

A new
handle class goes into `handles.json`; every phone then needs it. The hardware video decoder isn't a handle: a port
without one is not stopped.

### Tested on the phone

Those checks show that the parts are there, not that they work. That takes the handle tests (`crates/mship-handle-test`)
on the phone: data goes through each handle into a test VM and is found at the other end, also after it was taken back,
its service restarted or the VM killed. Stop your VMs first; the run borrows the screen, sound and radios and puts
everything back.

```
cargo xtask handle-test                      # the tests and their VM: target/handle-test.tar
cargo run -p mship-dev -- handles install    # onto the phone MSHIP_PORT names (another phone on the link is refused)
cargo run -p mship-dev -- handles run        # all of them, or e.g. `run --level host`, `run battery`
cargo run -p mship-dev -- handles confirm modem "<case>"    # you did what a case asks a person for, and it worked
```

`run` writes the port's `handle-results.json`: each case with its result and the sources it was made with; commit it. What
was measured stays in `target/handle-tests/` (it can name networks and addresses).

- Every build reports handles that aren't shown to work as a warning: never tested, failed, tested with other sources,
  waiting for a person, or "not here" although the port says it is.
- `--release` (`yocto/build.sh`, `cargo xtask boot-image|fit|dist`; or `MSHIP_RELEASE=1`) makes them errors.
  `--ignore-handles` turns those into warnings too.
- "Other sources" is any change to what the phone runs: the kernel, the device tree and `mship-init` (the phone says its
  stamp in `/proc/version`), or the programs, `dist/`, `host/` and the port's `rootfs/` (`/usr/share/mothership/build.json`).
  Test last, before the release. Not in the stamp: the versions of the packages the root is made with.

A pass is for the phone that was tested; `mship check` looks at each phone.

## Adding a device

1. Make the port repository with `port.json`, `handles.json`, `kernel/configs/<device>-host.config`, `boot/initramfs.json`,
   `boot/splash.png` and `rootfs/` (with `etc/mothership/device.json`); the rest of the table above as the phone needs.
2. Add it under the folder name `MSHIP_PORT` will use: `git submodule add <url> devices/<device>`.
3. Kernel: options only this phone needs in its fragment; drivers as patches in mothershipOS's `kernel/patches` (next
   free number, gated so they do nothing on other phones: [kernel/README](../kernel/README.md)).
4. `MSHIP_PORT=<device> cargo xtask boot-image`; keep the resolved
   `target/<device>/host-kernel/build/defconfig` as `kernel/configs/<device>-host.defconfig`.
5. Images: add `yocto/meta-<device>/` (`conf/layer.conf`, `conf/machine/<device>.conf`) to the port; then
   `yocto/build.sh <device>`.

Then follow the porting checklist below.

### device.json (`/etc/mothership/device.json`, from the port's rootfs)

| Key | Default | What |
|---|---|---|
| `panel.refresh_hz` | 60 | the panel's refresh rate (VMs render at it) |
| `panel.dpi` | 400 | the panel's density (the display handle's caps, the VMs' display) |
| `panel.scale` | 2 | the host session's scale |
| `panel.top_inset` | 0 | px kept free over a camera cutout (the terminals' top gap) |
| `home_key` | 217 (KEY_SEARCH) | the key code that, held 3 s, switches the screen between mothershipOS and the VM; a phone without a spare key: 0 (volume up and down held together for 1 s do it) |
| `backlight` | the first `/sys/class/backlight` entry | the panel's backlight |
| `boot.partition` | none | where `mship-system boot-image` / `mship-dev deploy` write the boot image (the nio: `boot_b`); absent: the phone boots its image another way |
| `dp_audio` | none | DisplayPort audio for a VM on the external display: `card` (ALSA id), `device`, `mixer` (`amixer cset` routes) |
| `modem.firmware` | `/lib/firmware/mothership/modem` | the files an external modem reads over TFTP (mship-modem) |
| `hardware` | nothing said | what the phone has, for the self check: `wifi`, `bluetooth`, `cellular`, `audio`, `cameras`, `sensors`, `location`, `fingerprint`, `video`, `usb` (host mode), `display-ext`, `battery`, each `true` (missing is an error), or `false` or the reason in words ("sound isn't ported to this phone yet": shown as not on this phone, no error). A key left out: when nothing is found the check says it can't tell |
| `video.decoder`, `video.encoder` | the V4L2 device named `*-decoder` / `*-encoder` | the hardware codec for VMs |

## What mothershipOS finds on the hardware

`mship_core::device` (crates/mship-core/src/device.rs). A port's kernel must make these visible the usual way:

| Part | Found as |
|---|---|
| panel | the connected DSI / eDP / DPI / LVDS DRM connector; its size from its mode; its card is the KMS device for sway |
| external display | the other connected connectors (lent to VMs, disabled for sway) |
| touchscreen | the input device with multi-touch positions and `INPUT_PROP_DIRECT` |
| volume keys | input devices with KEY_VOLUMEUP/DOWN and no axes or switches (a headset jack also reports volume keys) |
| power key, wake gesture | input devices with KEY_POWER or KEY_WAKEUP and no volume keys |
| CPU clusters | cpufreq policies; core names from each cluster's MIDR; the CPU modes' caps from each cluster's frequency table |
| GPU | the devfreq node named `*.gpu`; its name from the DT compatible (`qcom,adreno-650.2` → Adreno 650) |
| battery, charger | power supplies of type `Battery` and `USB` (a USB-C port's `tcpm-source` excluded) |
| Wi-Fi | the first wireless interface (`phy80211`) that isn't a band interface (`mshw*`); its radio from the interface |
| model | the DT `model` (Settings › System) |
| KVM | `/dev/kvm` |

The session's phone-specific sway lines are written at start (`mship-system session-setup`:
`/run/mothership/sway/device.conf` and `WLR_DRM_DEVICES`), so the sway config names no connector.

## The device services' configs (in the port's rootfs)

Each device service reads its file from `/etc/mothership/`; without one it serves nothing or uses its defaults.

| File | Service | What |
|---|---|---|
| `audio.json` | mship-audio | the PipeWire nodes of speaker, earpiece, headphones, mics |
| `camera.json` | mship-camera | per camera (DT path): its lights and ranger |
| `sensors.json` | mship-sensors | the sensor DSP (Qualcomm SEE): remoteproc, fastrpc device, its partitions, registry overrides, `prestarted` (Linux cannot start or stop the DSP; the port ships `mship-sensor-files.service`) |
| `gnss.json` | mship-gnss | the GNSS engine |
| `wifi-bridge.json` | mship-wifi-bridge | band interfaces (default `mshw2g`/`mshw5g` on the host station's radio) |
| `bt-bridge.json`, `usb.json`, `modem.json` | mship-bt-bridge, mship-usb, mship-modem | their controllers |

## Porting checklist

What it takes, with each port's state. Commands from mothershipOS unless noted.

| Step | How | nio | polaris |
|---|---|---|---|
| 1. Board DT | on the pinned LTS (`kernel/sources.lock.json`): upstream board DTS if there is one, else write one (the port's `boot/` for a FIT, `kernel/patches` for an in-tree DTS) | own DTS on 6.18 | upstream `sdm845-xiaomi-polaris.dts` |
| 2. Missing drivers | patches in `kernel/patches`, next free number; every phone gets them all, the generic ones (GPU render node separate from KMS, mship-vcam, boot logo) included | 0002-0046 | 0050-0059: panel NT35596S (from sdm845-mainline), panel power/mode pin, WLED and DPU handover from ABL, power key, cpufreq, charger and fuel gauge, fastrpc, ath10k |
| 3. Kernel config | the fragment: the SoC/board drivers built in for the root disk, the dev link and the panel (`common.config` has mothershipOS's requirements: KVM, cgroups, vhost/vsock, netfilter legacy, f2fs, udmabuf, NCM gadget, zstd modules, logo) | done | done (checked; `polaris-host.defconfig`) |
| 4. Boot image | `port.json boot`, `cargo xtask boot-image`; check the size against the partition | FIT | Android boot image v0, 29.9 MB |
| 5. Early firmware | `boot/initramfs.json` (GPU, anything the built-in drivers load before the root) | local blobs | GPU (linux-firmware + polaris zap), pinned |
| 6. Root firmware | `firmware/firmware.json` + `cargo xtask port-firmware`, or placed by hand | by hand | 22 files, pinned |
| 7. First boot | RAM boot or a spare slot; the dev link comes up (USB NCM 10.42.0.2, telnet 2323); `mship-init` stays in the RAM host without `mship-root` | done | done: RAM host, panel with logo and console |
| 8. EL2 | a way to start Linux at EL2: replace the hypervisor where secure boot isn't enforced (`mship-dev edl --info` shows which), else a two-image stage-1 that takes EL2 via `give()` (`boot.el2`) | u-boot in hyp_b | hyp swap closed (secure boot enforced, Xiaomi key fused); two images: stage-1 bring-up `give()` → mothershipOS (`boot.el2`, external el2 repo), merged kernel untested |
| 9. Persistent root | a partition named `mship-root` (ext4), data on `mship-data`; `mship-system install <release>` | done | open: which partition |
| 10. device.json | the keys above | done | done (no spare button: both volume keys) |
| 11. Device services | their configs; UCM and WirePlumber for audio; the DSPs' firmware | done | audio, sensors, cameras not in the board DT |
| 12. Workarounds | as scripts + units in the port's rootfs, never in mothershipOS | power key re-arm | none yet |
| 13. Docs | README state table, a doc per subsystem | done | done |

## A bootloader that hands over a running display

Qualcomm's ABL shows its splash and leaves the display running into Linux (the nio's u-boot chain doesn't). On
the Mi MIX 2S every part of that hand-over needed handling, in the port; check each on a new ABL phone:

- **The timing engine keeps streaming.** Mainline DPU doesn't stop an INTF the bootloader started: the DSI host then
  sends the panel's init commands one per frame into the video stream, and the panel stays dark until the second
  modeset. Sign: `dsi_cmds2buf_tx` ~16 ms apart with `drm.debug=0x6`, the INTF's frame counter running before the
  first modeset, SMMU faults on the splash address. (patch 0053)
- **The panel keeps its state.** A reset alone may not restart it; pins read at power-up (a mode select) only count
  after a power cycle. (patch 0051)
- **Pins the vendor driver sets that the mainline DT lacks:** compare the stock display node
  (`/proc/device-tree/soc/qcom,dsi-display@*` under Android: `qcom,panel-mode-gpio`, enable GPIOs). (patch 0051)
- **The backlight keeps the bootloader's setup.** `qcom-wled` skips its setup when the bootloader enabled the same
  strings, CABC included. Sign: `wled_ovp_irq` counting, fault register 0x08 = 0x02. (patches 0051, 0052)
- **Panel commands before the DSI host is up** fail with -22: the panel driver needs `prepare_prev_first`.
- Panel facts from the running stock kernel beat any table: the init sequence (`qcom,mdss-dsi-on-command`), supply
  voltages (`qpnp-labibb`), WLED settings — the unit's own `/proc/device-tree`.

## VM images

The VM images are the same on every phone: no phone's drivers, names or panel in a guest. The guest takes the
display's size from virtio-gpu and its density from the host: PixelOS from `androidboot.lcd_density` (mship-launch,
the panel's `dpi`), Linux guests from the display's EDID (crosvm derives its millimetres from that density; Sailfish
computes Silica's pixel ratio from it at boot). The refresh rate is the display's one mode. adb into PixelOS is over
vsock only, without a host key.
