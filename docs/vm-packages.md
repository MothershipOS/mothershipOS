# VM packages: how a VM gets onto the phone

mothershipOS builds no VM. A VM is a repository of its own (e.g.
[pixelOS_17_VM](https://github.com/MothershipOS/pixelOS_17_VM),
[ubuntu_26.04_desktop_VM](https://github.com/MothershipOS/ubuntu_26.04_desktop_VM)); mothershipOS installs it on the
phone from that repository, building it there, or from a package that was built elsewhere:

```
mship-system vm-install <repository | package> [--name <id>] [--from <id>] [--sha256 <sum>]
mship-system vm-repair <id>
mship vm remove <id>
```

- a **repository**: a git URL, or a directory. mothershipOS clones it and runs its `mothership-build`, which makes
  the package; the clone and everything the build left are removed afterwards. Use this when the VM can be built on
  the phone (Ubuntu: Ubuntu's cloud image plus a seed).
- a **package**, prebuilt: an archive (a URL or a file: `.tar`, `.tar.gz`, `.tar.xz`) or a directory. Use this when
  the VM cannot be built on the phone (PixelOS needs an AOSP tree and an x86 PC): its repository builds the archive
  and publishes it, e.g. as a release asset.

A [VM store](https://github.com/MothershipOS/vmstore) hosts packages for download, one folder per VM
(`<id>/package.tar.xz`, `info.txt`, an icon); its page shows each VM's `vm-install` command. The shell's VM store
(Home › VM store) lists one, by default mothershipOS's own, https://vmstore.buzz-ltd.com (another in the page's
Store row): search, install, and updates (mothershipd checks the store every 6 hours; an installed VM whose version
or checksum differs from the store's has one). A store's package may
also be a VM repository's source as an archive (with its `mothership-build`): it is built on the phone like a clone.

Running it again with a newer repository or package updates the installed VM; the user's data stays (see `keep` and
[Disks](#disks)). `--sha256` refuses an archive with another checksum; the store page passes the one the store tells.

`--from <id>`: the same VM, installed until now under another id. It becomes this package's VM, with its data, its
hardware, its name and its memory limit, and is updated:

```
mship-system vm-install <store>/pixelos-17/package.tar.xz --from pixelos
```

Only for the same VM: another system's data (PixelOS 16's for 17) isn't checked for.

## The user's name and memory limit
Both are settings of the user's, not the package's: the limit in `/var/lib/mothership/config/vms/<id>.json`, the names in
`/var/lib/mothership/config/vm-names.json`. An update keeps them. The
name is set with `mship vm rename <id> <name>` (`vm.rename` of mothershipd; `""`: the package's again), 40 characters at
most and no other VM's. It is only what is shown: the id and the folder stay.

## Removing a VM
On the VM's page, at its end: **Remove…**, or `mship vm remove <id>` (it asks for the VM's name; `--yes` doesn't ask). Both
say how much space comes free: what its files take on the disk, not the size its disks could grow to. The VM must be
stopped. A broken one (no `vm.json`, no record) can be removed too.

It is deleted for good: its folder with its disks (apps, files, accounts), and everything the phone keeps for it
elsewhere: its record, its name and memory limit, its fingerprints, its test results, a download from the store that was cut off.
Hardware assigned to it is mothershipOS's again. Other VMs and the phone's settings stay, the store shows the VM as not
installed, and one installed later under the same id starts clean. What is kept per VM is listed in
`crates/mship-core/src/vmdata.rs`; mship-check's guard test fails for a new place that is neither there nor known to be no VM's.

`mship-system vm-remove <id>` does it, for the shell and the command line (`vm.remove` of mothershipd). It moves the folder
to `/var/lib/mothership/removing/` in one step and then deletes: after a power loss the VM is either still whole, or gone and
the rest of it is deleted at the next start, or before a VM is installed under its id. No link in the folder is followed,
and a folder with something mounted in it is refused. A VM is installed, updated, repaired or removed one at a time.

## A VM is what its package says
A VM runs on every phone because its directory is the same on every phone: the installer computes the disks from the
package and nothing else, and a VM that is not what its package makes is not started.

- **The record.** `vm-install` writes `/var/lib/mothership/installed/<id>.json` (root's, `crates/mship-core/src/installed.rs`):
  the version, where the package came from and its checksum, and the checksum, size and time of every file the VM starts
  from. It is marked unfinished before the first change and finished after the last.
- **Before every start** mothershipd and the launcher compare the VM with its record and its disks with the package's
  table. No record, an unfinished one, a changed or missing file, or a disk with other partitions: the VM is not started,
  and the message says what differs and what to do. The self check shows the same (`vm.<id>.install`).
- **Repair** (`vm-repair <id>`, or the Repair button on the VM's page) makes the disks again what the package says, from
  the installed files; the user's data stays. A changed or missing file needs the package: `vm-install`. Nothing is
  repaired by itself.

## The package
A directory (or an archive of one) with:

| File | What |
|---|---|
| `vm.json` | the VM's manifest (`crates/mship-core/src/manifest.rs`); it must run on the installing release |
| `mothership-package.json` | how to install it (below) |
| the files the manifest names | its disks, kernel, initrd, ... (`boot.*`: paths inside the package) |

`mothership-package.json`:

```json
{
  "id": "pixelos-17",
  "version": "17.0.1",
  "disks": {
    "disk.img": {
      "partitions": [
        {"name": "misc", "mib": 1, "keep": true},
        {"name": "frp", "mib": 1, "keep": true},
        {"name": "boot_a", "mib": 64, "image": "pkg/images/boot.img"},
        {"name": "userdata", "mib": 32768, "image": "pkg/images/userdata.img", "keep": true, "grow": "f2fs"}
      ]
    }
  },
  "host_programs": ["resize.f2fs"]
}
```
(shortened: PixelOS has more partitions)

| Key | What |
|---|---|
| `id` | the VM's directory on the phone, `/var/lib/mothership/vms/<id>` (lowercase letters, digits, `-`; `--name` overrides it) |
| `version` | required: the package's version, shown on the phone and compared with a store's to offer updates (the VM repositories' release tasks write it, and the archive's `sha256`, into the store's `info.txt`) |
| `disks` | required: the VM's disks, by file ([Disks](#disks)). A package without it is refused as too old |
| `keep` | paths an update leaves as they are when the VM already has them: a used seed. The disks in `disks` are not named here. Everything else the package has replaces the installed copy; files the package does not have (logs, runtime state) stay |
| `install` | optional: a program in the package that prepares a new disk's contents, run in the VM's directory as `<install> install` when a disk was made new (Sailfish: unpacks its root file system). Not run on an update, and it must be able to run again after being cut off |
| `host_programs` | optional: the programs the build and the install step run on the phone, by name (coreutils and `sh` need no mention). They are looked for before anything is built or changed; one that is missing stops the install with its name and its Ubuntu package. The store's `info.txt` can carry the same list: the phone then says so before the download. Without it nothing is refused: what the phone lacks of the programs below is printed, and named again if the build or the install step fails |

## Disks
`disks` names each disk file and what it is (`crates/mship-disk`). Either a table of partitions:

| Key of a partition | What |
|---|---|
| `name`, `mib` | its name and size. Partitions lie one after another from 1 MiB, in this order |
| `image` | the file in the package it is filled from (raw or Android sparse); without it, it starts empty |
| `keep` | what the guest writes there stays through updates and repairs. The others are the package's: written again when their image changes |
| `grow` | `"f2fs"`: the last partition only. `mib` is its size on a new disk (`MSHIP_VM_DISK=<GiB>` for a bigger one), and the image's file system is grown to it; one that exists keeps its size |

or a whole disk, `{"min_gib": 32}`: a file the package brings (Ubuntu) or its install step fills (Sailfish), made at least
that big (`MSHIP_VM_DISK` for bigger) and never written again. `{}` sets no size.

An install, an update and a repair do the same: compute the table, and make the disk match it. If the table is right, only
images that changed are written. If it isn't (a partition is missing, or has another size or place), a new disk is built
beside the old one, the `keep` partitions are copied into it by name, and it takes the old one's place; this needs free
space for the data, and until then the old disk is untouched.

## The repository's build
A repository that can be built on the phone has an executable `mothership-build` at its root:
`mothership-build <out dir>` makes the package in `<out dir>`. It runs in the clone, as the session user, with a
small environment: `PATH`, `HOME`, `MSHIP_RELEASE` (the installing release), `MSHIP_VM_SSH_KEY` (the host's public
key for ssh into VMs, to authorize in the guest), `MSHIP_UPDATE=1` when the VM is installed already (the build may
then leave out what its package keeps) and every `MSHIP_*` setting of the caller (e.g. `MSHIP_VM_DISK`).
Both steps can count on a POSIX shell with coreutils, `awk`, `grep`, `sed`, `tar` (gzip, xz), `curl`, `git`, `python3`,
`resize.f2fs`, `e2fsck`, `resize2fs` and `debugfs` (`PROMISED` in `crates/mship-core/src/programs.rs`; the phone's self
check covers them). What it
needs from the network it downloads itself; what needs a PC (a kernel, packages) it takes from its own repository's
releases.

## Rules
- The package's paths stay inside it (no `/`, no `..`): `keep`, `install`, and vm.json's `boot.*` and `log` (a file
  name), `disks` and its images.
- Only regular files and directories are installed: a package with a symlink is refused, one with a device node,
  FIFO or socket is refused before anything runs, setuid and setgid bits are removed.
- A package gets no root: its build, its install step and the work on its disks run as the session user, like the VM itself.
- The VM must be stopped to update it.
- Nothing of the VM's is installed outside its directory.
- A VM runs on the phone through the contracts only (`docs/contracts/`): no phone drivers in it. Guest-side
  drivers for the contracts are mothershipOS's (`guest/drivers`), as source the VM builds in.
