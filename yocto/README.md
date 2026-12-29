# mothershipOS images (Yocto 6.0 "wrynose")

Builds a phone's complete, read-only images from source, and refuses to make them when something is missing.

**Needs work:** a phone with a `mship-root` partition (nio) can't start the images: `mship-init` takes them only from a data
partition ([how](#on-the-phone)), and that has not run on a phone yet; no flasher.
**Not implemented:** A/B copies; an `adb` that reaches VMs over vsock (OpenEmbedded's, 5.1, does not: the check stops on it);
SSH from Settings (it switches Ubuntu's `ssh.socket`).

```
./build                             # the targets: name, phone, whether it boots today
./build nio-uboot                   # everything for the phone, checked
./build nio-uboot --release         # only if every handle passed its tests on the phone
./build polaris-el2 --ignore-handles sensors:0,wifi:\*   # for once without these handles: a warning, not an error
./build polaris-el2 linux-mothership           # one recipe
./build polaris-el2 --shell 'bitbake -e'       # a command in the build environment
./build --on <host> nio-uboot       # on another computer; the images come to out/nio-uboot/
python3 -m unittest discover -s yocto/tests    # the build's own tests
```

Needs Docker and about 60 GB. Layers, downloads and output go to `$MSHIP_YOCTO` (default `~/mothership-yocto`); the
images to `build/tmp/deploy/images/<device>/mothership-<target>/`.

## Targets

Every `devices/<device>/port.json` gives two, without being listed anywhere. `port.json` `boot.boots` says which one
boots the phone today.

| Target | Boot image | How the kernel gets EL2 |
|---|---|---|
| `<device>-uboot` | `boot.itb`, a FIT ([boot.its](meta-mothership/recipes-bsp/boot-image/files/boot.its), the same for every phone) | u-boot stands in the hypervisor's place and starts it there |
| `<device>-el2` | `boot.img`, an Android image with two kernels | the first one (stage 1) comes up at EL1, takes EL2 and starts mothershipOS's ([contract](../docs/el2-contract.md)). Needs `el2/<soc>-EL2`; without it the target can't be built |

Both have the same kernel, system and port; only the boot image differs. BitBake gets the device as `MACHINE` and the
way to boot as `MSHIP_BOOT`.

## On another computer

`./build --on <host> <target>` copies the tree to `~/mothership-yocto/mothershipOS` there (after a build that runs there
has ended), builds, and copies the images back. `$MSHIP_BUILD_HOST` is the default host. The build goes on when the
connection drops or after Ctrl-C here. Its log is `~/mothership-yocto/logs/<target>.log`; `<target>.done` beside it holds
the exit code once it has ended.

## Images

| Image | What | Recipe |
|---|---|---|
| `boot.*` | kernel, device tree, initramfs (mship-init, busybox, early firmware, all modules) | `mship-boot-image` |
| `system.erofs` | mothershipOS and what it runs; no phone in it | `mothership-system` |
| `port.erofs` | the port's `rootfs/`, firmware and programs, laid over the system | `mothership-port` |
| `flash.json`, `check.txt` | sizes and hashes; what was checked | `mothership-images` |

## On the phone

For a phone without a `mship-root` partition: `system.erofs` and `port.erofs` in the folder `mship-images` of the data
partition (`userdata`, ext4). `mship-init` mounts both read-only, the port over the system. Only `/etc`, `/var`, `/home`
and `/root` can be written; what changes there is in `mship-images/state/<folder>/upper`, so it survives new images, and
a changed file hides the image's. Delete `state` for a fresh system.

- With both files there, an older root in `mship-root` is not used. If the images can't be mounted, or after 3
  unfinished starts, the phone stays in the RAM host. To use `mship-root` again, rename `mship-images`.
- The data partitions are mounted by the port's `etc/fstab`. It has no line for `/`: that would remount it.

## Where things are

- `meta-mothership/`: the distro. Sources come from this repository's working tree; patches from `host/`.
- `devices/<device>/yocto/meta-<device>/`: the machine. The recipes read the device's `port.json`, `kernel/` and `boot/`.
- `el2/<soc>-EL2/yocto/`: stage 1 of the `-el2` targets. Only the chosen target's layers are used.
- `../kernel/`: the stock kernel's version and the options every phone needs. `devices/<device>/kernel/` has the phone's
  patches, drivers and options; each device gets its own kernel.
- `layers.lock`: the pinned layers. Crates: each `Cargo.lock` is the list, read when the recipe is parsed.

## What stops a build

| Check | Where |
|---|---|
| a kernel option that `kernel/configs/common.config` or the device asked for isn't set, or the two contradict each other | `linux-mothership` |
| a firmware file is absent or isn't the pinned one; the boot image is over its partition | `mship-boot-image`, `mothership-port` |
| the phone lacks a handle of `handles.json` that isn't ignored for this build ([ports](../docs/ports.md#every-handle-or-no-build)) | `./build` before it starts, `mothership-images` against what was built |
| with `--release`: a handle isn't shown to work by its tests on the phone with these sources (else a warning) | the same two |
| `device.json`: a key misspelt, a panel fact unanswered | `mothership-images` |
| a program the Rust sources, a unit or a script starts isn't in the images | `mothership-images` |
| a library, a loader, a user, a unit or a folder something needs is missing | `mothership-images` |
| a module loaded by name isn't in this kernel | `mothership-images` |
| a device enabled in the device tree has no driver, or names firmware that isn't there | `mothership-images` |

What is missing on purpose stands with its reason in the port's `yocto/known-gaps.json` (`{"devices": {compatible: why},
"firmware": {file: why}, "handles": {handle: why}}`; missing handles are warned about); an entry that is no longer needed is an error too.
