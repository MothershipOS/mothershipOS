# mothershipOS images (Yocto 6.0 "wrynose")

Builds a phone's complete, read-only images from source, and refuses to make them when something is missing.

**Needs work:** the images are not booted by `mship-init` yet (it mounts an ext4 `mship-root`); no flasher.
**Not implemented:** A/B copies; an `adb` that reaches VMs over vsock (OpenEmbedded's, 5.1, does not: the check stops on it);
SSH from Settings (it switches Ubuntu's `ssh.socket`).

**EL2 bring-up (two images):** a device whose hypervisor can't be replaced (polaris) needs a Linux stage-1 that
prepares the SoC at EL1, takes EL2 with `give()`, then hands over to the stage-2 mothershipOS kernel. A port asks for
this with an optional `boot.el2` object in its `port.json` (see [ports](../docs/ports.md)); absent, the device boots
one image exactly as before (nio). `mship-boot-image` nests stage-2 inside stage-1 into one flashable `boot` image
("combined", polaris is A-only with no spare partition) or, with `"package": "separate"`, also deploys stage-2 as its
own `mothershipos` artifact. Verified here by `python3 -m unittest discover yocto/tests` and review only — no Yocto
build fits on this machine (~60 GB needed), and the merged kernel is **untested on polaris** (RAM-boot it first).

```
yocto/build.sh nio                  # everything for the phone, checked
yocto/build.sh nio --release        # only if every handle passed its tests on the phone
yocto/build.sh polaris --ignore-handles modem:0,audio:\*   # without handles the phone lacks: a warning, not an error
yocto/build.sh polaris linux-mothership        # one recipe
yocto/sync.sh <user@host>           # copy mothershipOS with its devices to a build host, then run build.sh there
python3 -m unittest discover yocto/tests       # the check's own tests
```

Needs Docker and about 60 GB. Layers, downloads and output go to `$MSHIP_YOCTO` (default `~/mothership-yocto`); the
images to `build/tmp/deploy/images/<machine>/mothership-<machine>/`.

| Image | What | Recipe |
|---|---|---|
| `boot.*` | kernel, device tree, initramfs (mship-init, busybox, early firmware, all modules) | `mship-boot-image` |
| `system.erofs` | mothershipOS and what it runs; no phone in it | `mothership-system` |
| `port.erofs` | the port's `rootfs/`, firmware and programs, laid over the system | `mothership-port` |
| `flash.json`, `check.txt` | sizes and hashes; what was checked | `mothership-images` |

## Where things are

- `meta-mothership/`: the distro. Sources come from this repository's working tree; patches from `host/`.
- `devices/<device>/yocto/meta-<device>/`: the machine. Its recipes read the device's `port.json`, `kernel/` and `boot/`.
- `../kernel/`: the kernel's source, patches and shared options. Each device gets its own kernel, built from them with
  the device's options.
- `layers.lock`: the pinned layers. Crates: each `Cargo.lock` is the list, read when the recipe is parsed.

## What stops a build

| Check | Where |
|---|---|
| a kernel option that `kernel/configs/common.config` or the device asked for isn't set, or the two contradict each other | `linux-mothership` |
| a firmware file is absent or isn't the pinned one; the boot image is over its partition | `mship-boot-image`, `mothership-port` |
| the phone lacks a handle of `handles.json` that isn't ignored for this build ([ports](../docs/ports.md#every-handle-or-no-build)) | `build.sh` before it starts, `mothership-images` against what was built |
| with `--release`: a handle isn't shown to work by its tests on the phone with these sources (else a warning) | the same two |
| `device.json`: a key misspelt, a panel fact unanswered | `mothership-images` |
| a program the Rust sources, a unit or a script starts isn't in the images | `mothership-images` |
| a library, a loader, a user, a unit or a folder something needs is missing | `mothership-images` |
| a module loaded by name isn't in this kernel | `mothership-images` |
| a device enabled in the device tree has no driver, or names firmware that isn't there | `mothership-images` |

What is missing on purpose stands with its reason in the port's `yocto/known-gaps.json` (`{"devices": {compatible: why},
"firmware": {file: why}}`); an entry that is no longer needed is an error too.
