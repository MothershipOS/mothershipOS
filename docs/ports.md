# Phone ports

mothershipOS has no phone in it. Everything specific to one phone lives in its **port**: a repository of its own, a
submodule in mothershipOS's `devices/<device>/` (`git submodule update --init` fetches them), with the phone's part of
the kernel (patches, drivers, options, device trees), its firmware, its files for the host root and its docs. The stock
kernel they apply to is mothershipOS's, one for all phones ([kernel/](../kernel/README.md)). At run time mothershipOS finds
the phone's parts on the hardware (`mship_core::device`); the little it can't find comes from the port's
`/etc/mothership/device.json`.

| Port | Phone | Boots as | State |
|---|---|---|---|
| `nio` ([motorola_nio](https://github.com/MothershipOS/motorola_nio)) | Motorola nio (SM8250) | `nio-uboot`: u-boot in hyp_b, FIT on boot_b, Linux at EL2 | Works, with VMs |
| `polaris` (xiaomi_polaris) | Xiaomi Mi MIX 2S (SDM845) | `polaris-el2`: Xiaomi ABL, stage 1 at EL1 takes EL2 and starts mothershipOS | Works, with Android and Linux VMs; gaps in its README |

## What a phone needs

- **An unlockable bootloader** that boots your own kernel (an Android boot image, or a chain like the nio's).
- **Linux at EL2 for VMs.** mothershipOS's VMs are KVM VMs. Qualcomm phones normally run their hypervisor at EL2 and
  start Linux at EL1. The nio runs u-boot in place of that hypervisor, which only works because that unit doesn't
  enforce secure boot. A phone that enforces secure boot (polaris) can't replace the hypervisor: a small Linux, stage 1,
  prepares the SoC at EL1, takes EL2 and starts mothershipOS, stage 2, at the entry point of
  [mothershipOS's EL2 contract](el2-contract.md). Stage 1 is a repository per SoC in `el2/` (`el2/sdm845-EL2`). Without EL2
  the host still runs (display, shell, Wi-Fi, Bluetooth) but no VM starts, and Settings › System says so.
- **Upstream (or near upstream) kernel support** for the SoC and board: mothershipOS builds its pinned LTS kernel with
  the port's patches; there's no vendor kernel.
- **A way back** when an image doesn't boot: an A/B slot left stock, `fastboot boot` from RAM, or an EDL kit
  (`mship-dev edl` with the phone's Firehose programmer). Xiaomi's EDL needs an authorised account: on such phones
  only `boot` (and `userdata`) may ever be written.
- **Whether the hyp can be replaced:** `mship-dev edl --info` (EDL mode, read only, no programmer) prints the OEM PK
  hash the boot ROM reports. All zeros: no OEM key is fused, which should mean that the hypervisor's signature isn't checked
  and `<device>-uboot` is open. Anything else, or no answer: take the fuses as blown and use `<device>-el2`. polaris fits
  this (a key, enforced); **not verified:** what the nio, which doesn't enforce it, answers, and other phones. Never test it by flashing a hypervisor.

## Building

```
./build                                   # the targets: two for each device, and which boot today
./build nio-uboot                         # the phone's images, checked
./build --on <host> polaris-el2           # on a build machine (default: $MSHIP_BUILD_HOST); the images come back to out/polaris-el2/
./build polaris-el2 linux-mothership      # one recipe
```

Every folder in `devices/` with a `port.json` gives two targets; nothing else lists devices.

| Target | The boot image | Boots today |
|---|---|---|
| `<device>-uboot` | `boot.itb`, a FIT: kernel, device tree, initramfs. u-boot runs in place of the hypervisor and starts Linux at EL2 | `nio-uboot` |
| `<device>-el2` | `boot.img`, an Android boot image: stage 1 from `el2/<soc>-EL2`, with mothershipOS inside. The phone's own boot loader starts it | `polaris-el2` |

`nio-el2` stops with an error: there is no `el2/sm8250-EL2`. `polaris-uboot` is built but doesn't boot: the phone enforces
secure boot. The rest of the images, and what stops a build: [yocto/README](../yocto/README.md).

There is one kernel source: `kernel/` is the stock kernel, its version in `sources.lock.json` and the options every phone
needs in `configs/common.config`. All patches belong to a device: its kernel is the stock one with
`devices/<device>/kernel/patches` in name order, `common.config` and the device's own options. Without patches it is the
stock kernel. A patch two phones need is in both folders, as the same file. Stage 1 is built from the same source and
patches with options of its own. An option of the port that contradicts `common.config` stops the build, as does any
option that doesn't resolve.

**For working on the host,** `mship-dev` and `cargo xtask` act on the port `MSHIP_PORT` names (its folder in `devices/`;
default `nio`): [dev-workflow](dev-workflow.md).

## The port repository

| Path | What |
|---|---|
| `port.json` | what the build needs (below) |
| `handles.json` | what provides each of mothershipOS's handles on this phone ([below](#every-handle-or-no-build)) |
| `handle-results.json` | what the handle tests found on this phone, written by `mship-dev handles` |
| `kernel/configs/<device>-host.config` | the phone's own options, on top of the arm64 defconfig trimmed to Qualcomm and `common.config`; every request is checked after `olddefconfig` (an unmet one fails the build) |
| `kernel/patches/*.patch` | all the patches of this phone's kernel, applied in name order; optional |
| `kernel/drivers/*.c` | its modules outside the kernel tree, built when port.json `kernel.modules` names them |
| `kernel/dts/` | board DTS kept outside the kernel tree (the nio's ABL path) |
| `boot/initramfs.json` | busybox (pinned) and the firmware needed before the root: `{path, url or local, sha256}`; `local` is relative to the port's folder |
| `boot/splash.png` | the boot logo (at most 224 colors; mothershipOS's logo unless the port has a reason) |
| `firmware/firmware.json` | optional: `{files: [{path: "lib/firmware/...", url, sha256}]}`, the root's firmware, in the images. Proprietary blobs: fetched at build time, never committed, and such a release is not for publishing |
| `rootfs/` | files laid over the system, only of the kinds [below](#what-a-port-may-contain): `etc/mothership/device.json`, the device services' configs (below), modules-load, modprobe, UCM, WirePlumber rules, workarounds as scripts with their units |
| `yocto/meta-<device>/` | the phone's Yocto layer (its machine) |
| `docs/`, `README.md` | the phone's state per subsystem (Works / Needs work / Broken / Not implemented) |
| `tools/`, `unbrick/` | the phone's own procedures (first contact, EDL layouts), on top of `mship-dev`; `tools/audio-scope.json` describes its audio for [audio-scope](../tools/audio-scope/README.md) |

### port.json

```json
{
  "name": "Xiaomi Mi MIX 2S", "soc": "SDM845",
  "kernel": { "fragment": "kernel/configs/polaris-host.config",
              "modules": ["mship_pdm", "mship_modem_edge", "mship_slpi_edge"] },
  "boot": { "boots": "el2", "dtb": "qcom/sdm845-xiaomi-polaris-el2.dtb", "partition": "boot", "max_size": 67108864, "cmdline": "...", "...": "..." },
  "firmware": "firmware/firmware.json"
}
```

- `kernel.fragment`: the options above.
- `kernel.modules`: optional, the modules outside the kernel tree this phone gets, each `<name>.c` in the port's
  `kernel/drivers`. Only the named ones are built.
- `soc`: names the EL2 stage, `el2/<soc>-EL2` (lower case: `SDM845` is `el2/sdm845-EL2`).
- `boot.boots`: `"uboot"` or `"el2"`, the target that boots the phone today.
- `boot.dtb`: the device tree the kernel builds, such as `qcom/sdm845-xiaomi-polaris-el2.dtb` (with a `/`); or `boot.dts`: the
  port's own board DTS, compiled with the port's `boot/` as include path; its Bluetooth address placeholder is replaced
  from the untracked `boot/bd-address`.
- `boot.partition`: where `mship-dev install` and `deploy` write the boot image.
- `boot.max_size`: the boot partition's size; a larger image fails the build.
- `boot.cmdline`: optional, mothershipOS's whole kernel command line, written to the device tree (`/chosen bootargs`).
- `boot.page_size`, `base`, `kernel_offset`, `ramdisk_offset`, `tags_offset`: the Android boot image's header, for `-el2`
  (numbers or "0x..." strings). From the stock boot image; the ramdisk must lie clear of where stage 1 loads
  mothershipOS ([el2-contract.json](../el2-contract.json) `load`).
- `abl_dtb` (the nio): `cargo xtask abl-dtb`'s board DTS and its captured board facts.

### What a port may contain

A VM that works on one phone has to work on every one, so what is around it is the same everywhere. `system.erofs` is one
file, byte for byte, for all phones built from the same sources; `mothership-images` compares it with the one built for
another phone. A port adds to it only what [host-layout.json](../host-layout.json) lists, and the build stops on anything
else:

- **files** of the kinds in `port_files`: device.json and the services' configs, modules, firmware, UCM, units, scripts;
- **no file of the system replaced,** and no partition named or mounted: `mship-init` mounts everything, by the label
  `mship-data`;
- **for a shared service only order and start conditions** (`port_drop_ins`). Anything else a phone needs is a unit of its own.

What only one phone has, measured or copied from it, isn't in an image: it lies on the data partition, and `device.json` `data`
names it, so that the self check misses it and nobody clears it away.

## Every handle, or no build

mothershipOS's `handles.json` lists the [handles](hardware-handles.md) a phone has to provide. What goes on a phone
(`./build <target>`) isn't built when the port lacks one. The error names each missing
handle and why. The ones a phone is known to lack stand with their reason in the port's `device.json`
(`"hardware": {"cellular": "why"}`): they are reported as a warning. On the phone the same answers decide what is offered to
VMs: a handle whose answer isn't `true` is never lent, and its reason is what the user sees. For one build, others can be
ignored too:

```
./build polaris-el2 --ignore-handles modem:0,audio:\*
MSHIP_IGNORE_HANDLES='modem:0 audio:*' ./build polaris-el2      # the same; `*`: every handle
```

A handle is there when all of this holds:

- `device.json` `hardware` says `true` for its kind; otherwise its text is the reason shown;
- the port's `handles.json` says what provides it: `"touch:panel0": { "devices": ["syna,rmi4-i2c"] }`. `devices`:
  compatibles, all of them on in the device tree; `driver`: the kernel module, for hardware the device tree doesn't match;
- its service's file is in `/etc/mothership` (audio, cameras, sensors, fingerprint);
- those devices are on in the device tree that was built, and this kernel has their drivers.

A new
handle class goes into `handles.json`; every phone then needs it. The hardware video decoder isn't a handle: a port
without one is not stopped.

### Tested on the phone

Those checks show that the parts are there, not that they work. That takes the handle tests (`crates/mship-handle-test`)
on the phone: data goes through each handle into a test VM and is found at the other end, also after it was taken back,
its service restarted or the VM killed. Stop your VMs first; the run borrows the screen, sound and radios and puts
everything back.

`mship-handle-test --vm <name>` does it with one of the user's VMs while it runs: each group its package takes is lent, taken
back and lent again, and has to be used by the guest (mship.wifi: a scan that reached it). What only a person can try, as
joining a network, is confirmed with `--confirm wifi-join` and kept with its date. The result stands in
`/var/lib/mothership/vm-tests.json` for that package and release; without one the VM's page says "not tested on this phone".

They lie in `/var/lib/mothership/handle-test` on the phone; `handles remove` takes them away. Results only count for the images
as they were built: nothing may be tried out (`mship-dev try`) meanwhile.

```
crates/mship-handle-test/vm/kernel/build.sh ../ubuntu_26.04_desktop_VM target/test-kernel    # the test VM's kernel, once
cargo xtask handle-test                      # the tests and their VM: target/handle-test.tar
cargo run -p mship-dev -- handles install    # onto the phone MSHIP_PORT names (another phone on the link is refused)
cargo run -p mship-dev -- handles run        # all of them, or e.g. `run --level host`, `run battery`
cargo run -p mship-dev -- handles confirm modem "<case>"    # you did what a case asks a person for, and it worked
```

`run` writes the port's `handle-results.json`: each case with its result and the sources it was made with; commit it. What
was measured stays in `target/handle-tests/` (it can name networks and addresses).

- Every build reports handles that aren't shown to work as a warning: never tested, failed, tested with other sources,
  waiting for a person, or "not here" although the port says it is.
- `./build --release` (or `MSHIP_RELEASE=1`) makes them errors.
  `--ignore-handles` turns those into warnings too.
- "Other sources" is any change to what the phone runs: the kernel, the device tree and `mship-init` (the phone says its
  stamp in `/proc/version`), or the programs, `dist/`, `host/` and the port's `rootfs/` (`/usr/share/mothership/build.json`).
  Test last, before the release. Not in the stamp: the versions of the packages the root is made with.

A pass is for the phone that was tested; `mship check` looks at each phone.

## Adding a device

1. Make the port repository with `port.json`, `handles.json`, `kernel/configs/<device>-host.config`, `boot/initramfs.json`,
   `boot/splash.png`, `rootfs/` (with `etc/mothership/device.json`) and `yocto/meta-<device>/` (`conf/layer.conf`,
   `conf/machine/<device>.conf`); the rest of the table above as the phone needs.
2. `git submodule add <url> devices/<device>`. `./build` now lists `<device>-uboot` and `<device>-el2`.
3. Kernel: options, patches and drivers in the port's `kernel/`. What another port has already (VM cameras, the boot logo,
   the GPU's render node) is copied from it: the patch and the options it brings ([kernel/README](../kernel/README.md)).
4. `./build <device>-uboot`, or for a phone that can't replace its hypervisor an EL2 stage in `el2/<soc>-EL2` and
   `./build <device>-el2`. Say in port.json `boot.boots` which one boots.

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
| `data` | none | what only this phone has, on the data partition: `{"wifi/mac": "what it is"}`, paths from the partition's top. No install or reset may remove it; the self check misses it |
| `dp_audio` | none | DisplayPort audio for a VM on the external display: `card` (ALSA id), `device`, `mixer` (`amixer cset` routes) |
| `modem.firmware` | `/lib/firmware/mothership/modem` | the files an external modem reads over TFTP (mship-modem); with neither the key nor the directory nothing is served (a modem inside the SoC has tqftpserv) |
| `modem.data` | the network device `mhi_hwip0` or `rmnet_ipa0` | the modem's data endpoint: `type` (`pcie`, `embedded`), `device`, `interface`, `rx`, `tx`, `qmap` (1 or 4), `datagrams`, `bytes`, each only where it differs from what is found; `false`: no data |
| `modem.online` | `false` | the modem starts with its radio off: switch it on, once per start, out of low power (QMI DMS mode 1) |
| `modem.boots_in` | none | another DMS mode the modem starts in, to go online from too (e.g. 5, which otherwise means that it is shutting down) |
| `modem.watch` | 0 (never) | seconds between questions to an idle modem, to notice one that died |
| `hardware` | nothing said | what the phone has, for the self check: `wifi`, `bluetooth`, `cellular`, `audio`, `headset`, `cameras`, `sensors`, `location`, `fingerprint`, `nfc`, `vibrator`, `video`, `usb` (host mode), `display-ext`, `battery`, each `true` (missing is an error), or `false` or the reason in words ("sound isn't ported to this phone yet": shown as not on this phone, no error). A key left out: when nothing is found the check says it can't tell |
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
| wake gesture's switch | `wakeup_gesture` (0/1, read when the panel turns off) on the parent of an input device with KEY_WAKEUP and no KEY_POWER: the touch driver waits for a double tap while the panel is off. Without it the touch handle offers no `wake_gestures` |
| CPU clusters | cpufreq policies; core names from each cluster's MIDR; the CPU modes' caps from each cluster's frequency table |
| NFC chip | `/dev/nci0`: whole NCI packets, power by open and close, nothing else (NXP over I2C: `mship_nci` in the port's `kernel/drivers`, one file for both phones; mainline's `nxp-nci` would take the chip and is off) |
| vibration motor | an input device with `FF_RUMBLE` and nothing else. Its driver holds what the motor may get (full strength is the vendor's highest voltage, from the vendor's device tree) and ends a vibration that never stops |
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
| `audio.json` | mship-audio | the PipeWire nodes of speaker, earpiece, headphones, mics, and what protects each speaker: without it no build and no sound ([contract](contracts/mship.audio-1.md#protection), [template](audio.json.example)) |
| `camera.json` | mship-camera | per camera (DT path): its lights and ranger; `max_fps` if its binned sensor mode is no faster than the full one |
| `sensors.json` | mship-sensors | the sensor DSP (Qualcomm SEE): remoteproc, fastrpc device, its partitions, registry overrides, `prestarted` (Linux cannot start or stop the DSP; the port ships `mship-sensor-files.service`) |
| `gnss.json` | mship-gnss | the GNSS engine |
| `wifi-bridge.json` | mship-wifi-bridge | band interfaces (default `mshw2g`/`mshw5g` on the host station's radio); `"asleep"`: `"on"` or `"off"`, whether the radio stays on for a connected VM while the phone sleeps. Without it: on if device.json `wake.network` is `true`, else off |
| `bt-bridge.json`, `usb.json`, `modem.json` | mship-bt-bridge, mship-usb, mship-modem | their controllers; `modem.json` also takes `online`, `boots_in` and `watch`, over device.json's |

## Porting checklist

What it takes, with each port's state. Commands from mothershipOS unless noted.

| Step | How | nio | polaris |
|---|---|---|---|
| 1. Board DT | on the pinned LTS (`kernel/sources.lock.json`): upstream board DTS if there is one, else write one (in the port's `boot/`, or as a patch in its `kernel/patches`) | own DTS on 7.3 | upstream `sdm845-xiaomi-polaris.dts` |
| 2. Missing drivers | patches in the port's `kernel/patches`; from another port, as they are: GPU render node separate from KMS, mship-vcam, boot logo | done | panel NT35596S (from sdm845-mainline), panel power/mode pin, WLED and DPU handover from ABL, power key, cpufreq, charger and fuel gauge, fastrpc, ath10k, the device trees of both stages |
| 3. Kernel config | the fragment: the SoC/board drivers built in for the root disk, the dev link and the panel (`common.config` has mothershipOS's requirements: KVM, cgroups, vhost/vsock, netfilter legacy, f2fs, udmabuf, NCM gadget, zstd modules, logo) | done | done |
| 4. Boot image | `port.json boot`, `./build <target>`; the size is checked against the partition | FIT | Android boot image v0 with both stages, 41.7 MB of 64 MiB |
| 5. Early firmware | `boot/initramfs.json` (GPU, anything the built-in drivers load before the root) | local blobs | GPU (linux-firmware + polaris zap), pinned |
| 6. Root firmware | `firmware/firmware.json` | local files, pinned | 22 files, pinned |
| 7. First boot | RAM boot or a spare slot; the dev link comes up (USB NCM 10.42.0.2, telnet 2323); `mship-init` stays in the RAM host without images | done | done: RAM host, panel with logo and console |
| 8. EL2 | a way to start Linux at EL2: replace the hypervisor where secure boot isn't enforced (`mship-dev edl --info` shows which), else a stage 1 that takes it (`el2/<soc>-EL2`) | u-boot in hyp_b | stage 1 from `el2/sdm845-EL2` (secure boot enforced, Xiaomi key fused) |
| 9. Its images | an ext4 partition labelled `mship-data`, then `mship-dev install` ([dev-workflow](dev-workflow.md#the-images-onto-the-phone)) | still on its Ubuntu root; [the move](https://github.com/MothershipOS/motorola_nio/blob/main/docs/boot.md#moving-to-the-images) | on `userdata` |
| 10. device.json | the keys above | done | done (no spare button: both volume keys) |
| 11. Device services | their configs; UCM and WirePlumber for audio ([audio-scope](../tools/audio-scope/README.md) shows and logs it live), [the speakers' protection](new-device.md#the-speakers); the DSPs' firmware | done | audio, sensors, cameras not in the board DT |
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
- **The panel's driver owns the backlight:** `drm_panel_of_backlight()` in its probe and `backlight = <&...>` on the
  panel's node. Without it the LEDs stay lit behind a panel that a VM switched off. Sign: `bl_power` 0 while the CRTC is
  off; the handle test "display-power: off and on". `default-brightness = <0>`: mship-init fades the boot logo in.
  (patches 0050, 0051)
- **Panel commands before the DSI host is up** fail with -22: the panel driver needs `prepare_prev_first`.
- Panel facts from the running stock kernel beat any table: the init sequence (`qcom,mdss-dsi-on-command`), supply
  voltages (`qpnp-labibb`), WLED settings — the unit's own `/proc/device-tree`.

## VM images

The VM images are the same on every phone: no phone's drivers, names or panel in a guest. The guest takes the
display's size from virtio-gpu and its density from the host: PixelOS from `androidboot.lcd_density` (mship-launch,
the panel's `dpi`), Linux guests from the display's EDID (crosvm derives its millimetres from that density; Sailfish
computes Silica's pixel ratio from it at boot). The refresh rate is the display's one mode. adb into PixelOS is over
vsock only, with a key allowed in Android's own dialog on the VM's screen; none is baked in.
