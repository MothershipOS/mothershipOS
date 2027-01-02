# Development workflow

Cargo and `cargo xtask` run in `mothershipOS/`; the port is its submodule in `devices/` (`devices/nio`;
`git submodule update --init` fetches it), and the VMs (`../pixelOS_17_VM`, `../ubuntu_26.04_desktop_VM`) are found
next to it. arm64 builds are cross-compiled on the PC or a build machine,
never emulated.

## Tools
| Tool | Where | What |
|---|---|---|
| `./build` | PC or build machine | a phone's complete images: `./build` lists the targets, `./build <target>` builds one, `./build --on <host> <target>` on a build machine ([ports](ports.md#building)) |
| `cargo xtask` | `xtask/` (PC) | `check` (clippy + tests), `handle-test` (the hardware tests' package), `abl-dtb`, [`screen-vm`](#the-screen-programs-on-a-virtual-display); it needs the libraries of `xtask/docker/Dockerfile` |
| `mship-dev` | `crates/mship-dev` (PC) | `sh`, `push`, `pull`, `install`, `deploy`, `try`, `handles`, `proxy`, `console`, `edl`, `uart`, `backup`; `cargo run --release -p mship-dev -- --help`. It acts on the phone `MSHIP_PORT` names (default nio) and refuses another one |
| `mship-system` | `crates/mship-system` (phone, root) | `vm-install <repository \| package>`, and the system jobs its units run |
| `mship` | `crates/mship` (phone) | mothershipd's command line: VMs, hardware handover, screen, power; `mship check`: the self check (JSON, exit code 1 when something blocks) |

## Link to the phone
- USB-NCM: phone `10.42.0.2`, PC `10.42.0.1` (NetworkManager profile `mothership-usb`). SSH is off until it is
  switched on in Settings. `telnetd` on :2323 serves `mship-dev sh`.
- `mship-dev sh 'cmd' [timeout]` runs a shell command on the phone and mirrors it into the UART monitor log
  (`devices/nio/tools/uart/live.log`, override with `NSH_LIVE_LOG`). It mangles long multi-line commands and
  heredocs: `mship-dev push script.sh /tmp/script.sh`, then run that.
- `mship-dev push <file> <path>` and `pull <path> [file]` copy one file and compare its hash.
- The phone has no internet until Wi-Fi is up. `mship-dev proxy` is an HTTP/HTTPS proxy on 10.42.0.1:3128; `mship-timesync`
  uses it too.
- `mship-dev uart` is the debug UART monitor, `mship-dev console` the diagnostic initramfs shell over USB ACM.

## The images onto the phone

`./build <target>` makes them in `out/<target>/` (with `--on <host>`: on a build machine, copied back). Every phone has the
same layout: a boot image, and everything else on the data partition ([host-layout.json](../host-layout.json),
[architecture](architecture.md#storage)).

```
mship-dev install                 # out/<target> of this phone, then restart
mship-dev install --back          # the images and the boot image from before the last install; again: forth
```

- The hashes are compared on the phone before anything is changed, the images are swapped by renaming, and the boot image is
  read back. The set before is kept in `mship-images/previous`; after 3 unfinished starts mship-init takes it.
- It works in the running system and in the RAM host. Settings, VMs and the port's own data stay.
- **A phone that boots `el2` (polaris) has no EDL way back,** so its boot image must have run first: the tool compares the build
  in `/proc/version` with the image and refuses otherwise. For a new one: bootloader, `fastboot boot out/polaris-el2/boot.img`,
  then `mship-dev install`. A started boot image runs with the images that are on the phone.
- **Fresh install:** stop the VMs, then remove `mship-images/state` and `mothership` on the data partition from the RAM host,
  but nothing that `device.json` `data` names: that exists only on this phone.

## polaris: back from these images to the ones with sway

The ones with sway are the build `polaris-7.3.11-20270101-modem6`. **Not tried on a phone.** After one `mship-dev install`
over it:

| Where | Holds |
|---|---|
| boot partition | the new boot image (`mship-images/boot.old`: the one with sway's) |
| `mship-images/current/` | the new `system.erofs`, `port.erofs` |
| `mship-images/previous/` | the ones with sway |
| `mship-images/state/`, `mothership/`, `bluetooth/` | settings and VMs: one copy, used by both, never swapped |

```
export MSHIP_PORT=polaris
mship-dev install --back                       # stop the VMs first; restarts. Again: forth
```

It needs the dev link, not the screen, and `previous/` still to be the set with sway: a second install of newer images
replaces it. Otherwise, or when the new images don't come up, from the build's folder (`boot.img`, `system.erofs`,
`port.erofs`, `flash.json`):

```
fastboot boot <folder>/boot.img                # phone in fastboot (volume down + power); writes nothing
MSHIP_PORT=polaris mship-dev install <folder>  # images and boot partition, once it runs
```

After 3 unfinished starts mship-init takes `previous/` by itself, but the boot partition stays the new one: use the second
way (`--back` then finds nothing from before). A start counts as finished when systemd is up, whether or not the screen is.

**Data and settings** stay, in both directions: VMs and their disks, which VM has what hardware, memory limits, Wi-Fi,
SSH, Bluetooth, battery, screen, region and time zone, CPU mode, the store's address. The images with sway show the VMs
under their packages' names and leave the user's names (`config/vm-names.json`), the size of text and keyboard language
(`/home/mship/.config/mothership/ui.json`) and `config/theme.toml` as they are. A VM removed under them leaves its name
behind: installed again under the same id, it has it again.

The numbers of some system groups differ by one between the two (the newer images have no group `seat`). What is kept of
them on the phone, old journals' group above all, then belongs to the neighbouring group; nothing of VMs, settings or
`/home` is concerned.

## Kernel, device tree, initramfs

One build makes them too, so what is tried is what ships. The loop:

```
./build --on <host> nio-uboot mship-boot-image       # only the boot image, to out/nio-uboot-boot/
mship-dev deploy out/nio-uboot-boot/boot.itb         # writes the boot partition, reads it back, restarts
```

polaris: `fastboot boot out/polaris-el2-boot/boot.img` starts it from RAM; `mship-dev deploy` when it is good. The modules
travel in the boot image. What a kernel consists of: [kernel/](../kernel/README.md). u-boot (the nio's hyp_b) is written over
EDL: `mship-dev edl --program …` (the port's
[boot notes](https://github.com/MothershipOS/motorola_nio/blob/main/docs/boot.md)).

## One program

```
cargo build --release --target aarch64-unknown-linux-gnu -p mothershipd     # cross-compiled
mship-dev try target/aarch64-unknown-linux-gnu/release/mothershipd          # instead of the images' one
mship-dev try mothershipd --off                                             # the images' own again
```

`try` lays the file over the installed one and restarts the service that runs it. A restart of the phone ends it. The images
are read-only, so nothing can be left behind; `mship check` and `mship-dev handles` say when something is tried out, and
no test result counts then. A program linked with the PC's newer libraries doesn't start: build it in
`xtask/docker/Dockerfile`, or as the images do (`./build <target> mothershipos`). While `mship-screen` restarts, the
picture stays. Restarting `mship-home` restarts only the home screen.

## The home screen, on a PC
From the repository's folder, in a terminal of a Wayland desktop; it needs a GPU:

```
cargo run -p mship-home -- --sim --theme crates/mship-liquid/theme.toml
```

A phone-shaped window with simulated VMs; the mouse is the finger. `--sim=states --inset 24` shows every state of a VM and a
camera's cutout; `--help` says what else there is. With `MSHIP_LOG=debug` it tells how many pictures it drew before each rest: at
rest none.

The look is the theme file, and saving it changes the window at once:
- on the PC the one `--theme` names: `crates/mship-liquid/theme.toml` is the built-in look with every value explained (a change to
  it is in the next build), or a copy of it anywhere. Without `--theme` it is the built-in look
- on the phone `/var/lib/mothership/config/theme.toml`, only the values that are to differ; it isn't there at first and is kept
  over updates

## The screen programs on a virtual display
`cargo xtask screen-vm -- <command>` runs a command in a QEMU/KVM machine of its own, so that what takes a display can be
tried without touching the PC's session or DRM card. It needs `/dev/kvm`; the first run downloads QEMU and the running
kernel's image from the distribution into `~/.cache/mothership/screen-vm` (nothing is installed; `--fetch` does only that).

```
cargo build -p <package>
cargo xtask screen-vm --out /some/folder -- target/debug/<program>
```

- The guest is the PC's own `/`, read-only, with the PC's kernel and no network. The command runs as root in the
  repository's folder with `MSHIP_SOFTWARE_GL=1`; its output (both streams as one) and its exit code come back.
- `/tmp`, `/run`, `/root` and `/var/lib` are empty tmpfs: a file the PC has there isn't seen. `--out <folder>` is writable, at
  the same path inside (also `$MSHIP_OUT`).
- The display is vkms, `/dev/dri/card0`: `Virtual-1` (connected) and `Virtual-2` (the external screen, disconnected), each
  with a CRTC, primary, overlay and cursor plane and a writeback connector; CRCs in `/sys/kernel/debug/dri/0/crtc-*/crc`.
  `echo 1 > $MSHIP_EXTERNAL_STATUS` plugs the external screen in, `echo 2 >` pulls it (a kernel without vkms in configfs
  has one screen and no such variable). udev runs; apart from a power button, the input devices are those made through `/dev/uinput`.
- `--timeout <s>` (180; exit code 124), `--keep-log` keeps the guest's console; it is kept too when the time runs out or
  the machine dies.

## VMs
mothershipOS builds no VM. Each VM repository has its own build; the phone installs it with
`mship-system vm-install` ([vm-packages.md](vm-packages.md)). PixelOS is built on a build machine with the PixelOS
tree ([android-vm.md](https://github.com/MothershipOS/pixelOS_17_VM/blob/main/docs/android-vm.md)).

## Rules
- Slot A is untouched stock Android (fallback). Slot B is the development slot: writing **boot_b** (FIT) and
  **hyp_b** (u-boot) is a routine development step and needs no approval each time. Secure boot is not enforced
  on this unit. A FIT or u-boot that doesn't boot means EDL recovery: `mship-dev edl` with the recovery set in
  `devices/nio/unbrick/` (loader + stock hyp; a known-good FIT `devices/nio/boot/nio-el2-known-good.itb`).
- Writing or wiping any other partition (slot A, modem/EFS, persist, userdata, GPT) needs explicit approval from
  the user. RAM boots and reboots are fine.
- Back up before risky work: `mship-dev backup partition|chunked|firmware` (to a NAS: `--nas` or `MSHIP_NAS`);
  backups stay out of the repositories.
- Never put FIT load addresses inside DT `no-map` reserved ranges (bus stall → watchdog).
- Never read Q6/LPASS MMIO directly from userspace: it resets the SoC.
- The speaker amp only leaves -36 dB on the protected route (Awinic SKT in the ADSP with V/I feedback); never
  give it full gain on a path that can run without that protection (`devices/nio/docs/audio.md`).
- An oops in a system-wq work item can wedge that CPU's pool (UFS I/O hangs). `echo 0 >
  /sys/devices/system/cpu/cpuN/online` with N from the oops unsticks it.

## Commits
Sources and docs only; build outputs, firmware blobs, boot images and device dumps stay local (`.gitignore`).
Large or proprietary files never go into history; proprietary firmware is listed by checksum only. Before pushing, check what would be published for personal data.

## Something new the phone must have

A program, device node, file or folder the sources start using needs a check in `crates/mship-check/src/list.rs`: what
the user can't do without it, and what gets it. Phone › Self check, a VM's page, the store and `mship check` show it
before anything fails. `cargo xtask check` scans the crates, `dist/rootfs`, the ports in `devices/`, and the VM repositories
next to this one, and fails naming whatever no check covers (`crates/mship-check/tests/guard.rs`; exceptions go there with
their reason). It can't see names put together at run time, libraries loaded with dlopen, or what a downloaded VM
package runs: a package says that itself (`host_programs`, [VM packages](vm-packages.md)).
