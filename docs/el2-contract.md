# mothershipOS EL2 hand-over contract

mothershipOS defines **one** entry point for being handed a phone at EL2. Every **el2 stage** — the code that
takes a particular SoC from where its boot chain leaves off up to EL2 — must deliver the boot CPU to that entry
point. mothershipOS owns the contract; each el2 stage follows it. The canonical, machine-readable form is
[`el2-contract.json`](../el2-contract.json) at the repository root (alongside `handles.json`); this file is its
prose. The version there (`version`) is the ABI version. There is one copy of it, this repository's.

## Why a contract

mothershipOS's VMs are KVM VMs, so Linux must run at **EL2**. How a phone reaches EL2 is entirely SoC- and
unit-specific (the nio runs u-boot in place of the hypervisor; the Polaris can't replace its hyp and instead boots
a small kernel at EL1 that installs an EL2 hook and `give()`s). None of that belongs in mothershipOS. What
belongs in mothershipOS is the **single interface** those routes converge on: load the mothershipOS kernel here,
with the devicetree there, and enter it at EL2 in this state. That is this contract.

## The entry point (ABI v1)

The boot CPU enters the mothershipOS kernel's arm64 `Image` per
`Documentation/arch/arm64/booting.rst`, with one difference: it enters at **EL2**, not EL1, because the el2 stage
already owns EL2 and leaves it owned.

| What | Value |
|---|---|
| Exception level at entry | **EL2** |
| PC | `kernel_base` (the Image's first byte) |
| `x0` | `dtb_base` — physical address of the devicetree blob |
| `x1` / `x2` / `x3` | `0` (reserved) |
| MMU | off |
| D-cache | off |
| Interrupts | masked (DAIF set) |
| Secondary CPUs | parked; mothershipOS brings them up via the dtb (spin-table / PSCI) |

### Load layout (v1 defaults)

| Region | Physical base |
|---|---|
| `Image` (raw arm64, uncompressed) | `0x81c00000` |
| devicetree blob | `0x84c00000` |
| initrd | `0xa0000000` |

The initrd window starts at `load.initrd_base` and is `load.initrd_size` (`0x3000000`, 48 MiB) long: a larger initrd
fails the build, as does a kernel whose size in memory reaches `dtb_base`.

## What each side provides

- **mothershipOS** builds, to this contract: the kernel `Image`, the initramfs, and a devicetree that carries
  `/chosen linux,initrd-start`/`-end` over the initrd, a mappable `/reserved-memory` window for the initrd
  payload, and the device's `/reserved-memory` no-map regions. The regions stand in the device's own DTS; the build
  writes the initrd's place.
- **The el2 stage** loads those three artifacts to the addresses above, verifies the `Image` magic
  (`0x644d5241` at `kernel_base + 0x38`) and the dtb magic (`0xd00dfeed`), then hands over to the entry point and
  keeps EL2 owned. It must not return, and must not touch the APSS watchdog — mothershipOS feeds that from inside
  (`mship-init`, the `qcom,apss-wdt-*` node).

**Stage 1's log (optional).** The initrd starts with an uncompressed cpio member `stage1-handoff`: 1 MiB of data at
`initrd_base + 0x80` that begins with `MSLOG1 `. An el2 stage that finds this magic may write its kernel log there
before the hand-over (a 64-byte header line, then the text).

## Which phones use it

Every device has a target `<device>-el2` ([ports](ports.md#building)). It takes the stage from `el2/<soc>-EL2`, the SoC from
port.json `soc`, and stops when that folder isn't there. Today: `el2/sdm845-EL2`, for polaris. In `<device>-uboot` the boot
chain starts the kernel at EL2 itself, without a stage.

## What an el2 stage delivers

Its Yocto layer has the recipe `mship-el2-stage1`, which deploys:

| File | What |
|---|---|
| `el2-stage1-kernel` | stage 1's gzip `Image` with its devicetree appended, built from the same kernel source and patches as mothershipOS's |
| `el2-stage1-root.tar` | its root folder, with the hand-over program `bin/autolaunch`; the build adds `payload/{Image,initrd,dtb}`, mothershipOS |
| `el2-stage1-cmdline` | its kernel command line |

The build packs them into one Android boot image. The stage's load and entry addresses are generated from
`el2-contract.json`, so the numbers live in one place.
