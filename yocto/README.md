# mothershipOS images (Yocto 6.0 "wrynose")

Builds a phone's complete, read-only images from source, and refuses to make them when something is missing.

**Not verified:** these images and the layout below have not been built or started since the layout became the same for all
phones; the nio has not started from images at all.
**Not implemented:** A/B boot partitions.

```
./build                             # the targets: name, phone, whether it boots today
./build nio-uboot                   # everything for the phone, checked
./build nio-uboot --release         # only if every handle passed its tests on the phone
./build polaris-el2 --ignore-handles sensors:0,wifi:\*   # for once without these handles: a warning, not an error
./build polaris-el2 linux-mothership           # one recipe
./build --on <host> nio-uboot mship-boot-image # only the boot image, to out/nio-uboot-boot/: the kernel loop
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

If the host runs the build queue buildslots and `slotctl` is installed here, the build goes through the queue instead (job
`yocto-mothership`): `slotctl status` shows it, `slotctl log <id>` has its log. A build whose source was replaced by a later copy
before it started fails and says so.

## Images

| Image | What | Recipe |
|---|---|---|
| `boot.*` | kernel, device tree, initramfs (mship-init, busybox, early firmware, all modules) | `mship-boot-image` |
| `system.erofs` | mothershipOS and what it runs; no phone in it | `mothership-system` |
| `port.erofs` | the port's `rootfs/`, firmware and programs, laid over the system | `mothership-port` |
| `flash.json`, `check.txt` | hashes and the builds they are of, for `mship-dev install`; what was checked | `mothership-images` |

## On the phone

`mship-dev install` puts them there ([how](../docs/dev-workflow.md#the-images-onto-the-phone)). They lie in
`mship-images/current` on the data partition ([the layout](../docs/architecture.md#storage)). `mship-init` mounts both
read-only, the port over the system. Only `/etc`, `/var`, `/home` and `/root` can be written; what changes there is in
`mship-images/state/<folder>/upper`, so it survives new images, and a changed file hides the image's. The self check names
such files, except the settings a phone is meant to change (`phone_files` in host-layout.json).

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
| a port has a file it may not have, replaces one of the system's, or changes how a shared service runs ([ports](../docs/ports.md#what-a-port-may-contain)) | `mothership-images` |
| `system.erofs` isn't the one built for another phone from the same sources | `mothership-images` |
| `device.json`: a key misspelt, a panel fact unanswered | `mothership-images` |
| a program the Rust sources, a unit or a script starts isn't in the images | `mothership-images` |
| the session's configuration (`sway.conf`): the images' own sway doesn't accept it, or it names a program or file they don't have | `mothership-images` |
| an icon the sources name isn't in `crates/mship-shell/icons`, all of them compiled into the shell | `mothershipos` |
| an icon of GTK's own widgets is in neither GTK nor the shell; a character in the sources' texts is in no font of the images | `mothership-images` |
| a library, a loader, a user, a unit or a folder something needs is missing | `mothership-images` |
| a module loaded by name isn't in this kernel | `mothership-images` |
| a device enabled in the device tree has no driver, or names firmware that isn't there (a file taken from the phone's own partitions at boot counts when its service's configuration names it and a unit fetches it) | `mothership-images` |

What is missing on purpose stands with its reason in the port's `yocto/known-gaps.json` (`{"devices": {compatible: why},
"firmware": {file: why}}`); an entry that is no longer needed is an error too. Missing handles stand in its `device.json`.
