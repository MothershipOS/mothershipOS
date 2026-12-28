# Development workflow

Cargo and `cargo xtask` run in `mothershipOS/`; the port is its submodule in `devices/` (`devices/nio`;
`git submodule update --init` fetches it), and the VMs (`../pixelOS_16_VM`, `../ubuntu_26.04_desktop_VM`) are found
next to it. arm64 builds are cross-compiled on the PC or a build machine,
never emulated.

## Tools
| Tool | Where | What |
|---|---|---|
| `cargo xtask` | `xtask/` (PC) | `check` (clippy + tests), `host-kernel`, `initramfs`, `fit`, `gpu`, `sway`, `vhost-sound`, `dist`, `abl-dtb`; `cargo xtask help` |
| `mship-dev` | `crates/mship-dev` (PC) | `sh`, `proxy`, `console`, `deploy`, `edl`, `uart`, `backup`; `cargo run --release -p mship-dev -- --help` |
| `mship-system` | `crates/mship-system` (phone, root) | `install <tar>`, `setup`, `boot-image <fit>`, `vm-install <repository \| package>`, and the system jobs its units run |
| `mship` | `crates/mship` (phone) | mothershipd's command line: VMs, hardware handover, screen, power; `mship check`: the self check (JSON, exit code 1 when something blocks) |

## Link to the phone
- USB-NCM: phone `10.42.0.2`, PC `10.42.0.1` (NetworkManager profile `mothership-usb`). `ssh root@10.42.0.2`
  works (key auth). `telnetd` on :2323 serves `mship-dev sh`.
- `mship-dev sh 'cmd' [timeout]` runs a shell command on the phone and mirrors it into the UART monitor log
  (`devices/nio/tools/uart/live.log`, override with `NSH_LIVE_LOG`). It mangles long multi-line commands and
  heredocs: for anything longer, serve a script over HTTP from 10.42.0.1 and run it with `wget` on the phone.
- The phone has no internet until Wi-Fi is up. `mship-dev proxy` is an HTTP/HTTPS proxy on 10.42.0.1:3128 for apt.
  Set the clock after boot (`date -u -s …`) before apt, unless `mship-timesync` has run.
- `mship-dev uart` is the debug UART monitor, `mship-dev console` the diagnostic initramfs shell over USB ACM.

## Kernel, DT, initramfs (nio)
- `cargo xtask host-kernel` builds the kernel and modules (the pinned LTS from `kernel/sources.lock.json` +
  `kernel/patches`, options `kernel/configs/common.config` + `devices/nio/kernel/configs/nio-host.config`;
  [kernel/](../kernel/README.md)), `cargo xtask initramfs` the initramfs (mship-init, busybox, early firmware), `cargo xtask boot-image` (or `fit`)
  the FIT (`devices/nio/boot/nio-el2.its`: kernel + DTB + initramfs) in `target/boot/nio-el2.itb`. Other phones:
  `MSHIP_PORT=<device>` ([ports](ports.md)).
- `mship-dev deploy [image]` writes it to the boot partition (device.json boot.partition: the nio's boot_b) from the running phone, verifies it and reboots
  (`--no-reboot` to skip that). On the phone itself: `mship-system boot-image <fit> [--reboot]`.
- u-boot (hyp_b) is written over EDL: `mship-dev edl --program …` (the port's
  [boot notes](https://github.com/MothershipOS/motorola_nio/blob/main/docs/boot.md)).
- Modules ship with the release (`cargo xtask dist`); modules from the same tree and config load without
  reflashing.

## EL2 bring-up (polaris, two images)

polaris can't replace its hyp, so it is a **two-image** port: a Linux stage-1 bring-up prepares the SoC at EL1, takes
EL2 with `give()`, then hands over to the stage-2 mothershipOS kernel ([ports](ports.md#port.json) `boot.el2`,
[devices/polaris/docs/el2.md](https://github.com/MothershipOS/xiaomi_polaris/blob/main/docs/el2.md)). The stage-1
bring-up is a **separate external repository** (`MothershipOS/sdm845-EL2`, the `el2/sdm845-EL2` submodule), not in mothershipOS or the port; the
port references it through `boot.el2` (artifact names) and `PORT_EL2_DEPENDS` (build deps). `mship-boot-image` nests
stage-2 inside stage-1 into one `boot.<ext>` (`package: "combined"`). The merged kernel is **untested on polaris**:
RAM-boot it first (`fastboot boot boot.img`), never flash an unproven image. No full Yocto build fits on the current
PC (~60 GB); verify the recipes with `python3 -m unittest discover yocto/tests` and review.

## Host userspace
`cargo xtask dist` builds the release tarball (programs, `dist/rootfs` and the port's `rootfs/`, crosvm, sway,
vhost-device-sound). It and the boot image need every handle of `handles.json` from the port, or `--ignore-handles`
([ports](ports.md#every-handle-or-no-build)). `mship-system install <tar>` on the phone installs it and runs `mship-system setup` (packages,
the mship user, audio, swap). Restarting `mship-sway` restarts the whole session.

## VMs
mothershipOS builds no VM. Each VM repository has its own build; the phone installs it with
`mship-system vm-install` ([vm-packages.md](vm-packages.md)). PixelOS is built on a build machine with the PixelOS
tree ([android-vm.md](https://github.com/MothershipOS/pixelOS_16_VM/blob/main/docs/android-vm.md)).

## Rules
- Slot A is untouched stock Android (fallback). Slot B is the development slot: writing **boot_b** (FIT) and
  **hyp_b** (u-boot) is a routine development step and needs no approval each time. Secure boot is not enforced
  on this unit. A FIT or u-boot that doesn't boot means EDL recovery: `mship-dev edl` with the recovery set in
  `devices/nio/unbrick/` (loader + stock hyp; known-good FIT `devices/nio/boot/nio-el2-known-good.itb`).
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
Large or proprietary files never go into history. Before pushing, check what would be published for personal data.

## Something new the phone must have

A program, device node, file or folder the sources start using needs a check in `crates/mship-check/src/list.rs`: what
the user can't do without it, and what gets it. Phone › Self check, a VM's page, the store and `mship check` show it
before anything fails. `cargo xtask check` scans the crates, `dist/rootfs`, the ports in `devices/`, and the VM repositories
next to this one, and fails naming whatever no check covers (`crates/mship-check/tests/guard.rs`; exceptions go there with
their reason). It can't see names put together at run time, libraries loaded with dlopen, or what a downloaded VM
package runs: a package says that itself (`host_programs`, [VM packages](vm-packages.md)).
