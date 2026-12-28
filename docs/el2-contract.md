# mothershipOS EL2 hand-over contract

mothershipOS defines **one** entry point for being handed a phone at EL2. Every **el2 stage** — the code that
takes a particular SoC from where its boot chain leaves off up to EL2 — must deliver the boot CPU to that entry
point. mothershipOS owns the contract; each el2 stage follows it. The canonical, machine-readable form is
[`el2-contract.json`](../el2-contract.json) at the repository root (alongside `handles.json`); this file is its
prose. The version there (`version`) is the ABI version; an el2 repo pins the version it implements.

## Why a contract

mothershipOS's VMs are KVM VMs, so Linux must run at **EL2**. How a phone reaches EL2 is entirely SoC- and
unit-specific (the nio runs u-boot in place of the hypervisor; the Polaris can't replace its hyp and instead boots
a bring-up kernel at EL1 that installs an EL2 hook and `give()`s). None of that belongs in mothershipOS. What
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

A port may override these in `boot.el2` **only** if its RAM map forces it; the ABI above never changes. The
initrd base is the base of the payload window a port sizes with `boot.el2.payload_size`.

## What each side provides

- **mothershipOS** builds, to this contract: the kernel `Image`, the initramfs, and a devicetree that carries
  `/chosen linux,initrd-start`/`-end` over the initrd, a mappable `/reserved-memory` window for the initrd
  payload, and the device's `/reserved-memory` no-map regions. The image build fills the initrd and reserved
  nodes from the port's `boot.el2` (`payload_size`, `reserved[]`) and this contract's `initrd_base`.
- **The el2 stage** loads those three artifacts to the addresses above, verifies the `Image` magic
  (`0x644d5241` at `kernel_base + 0x38`) and the dtb magic (`0xd00dfeed`), then hands over to the entry point and
  keeps EL2 owned. It must not return, and must not touch the APSS watchdog — mothershipOS feeds that from inside
  (`mship-init`, the `qcom,apss-wdt-*` node).

## How a phone opts in

A port declares it needs an el2 stage with the `boot.el2` object in its `port.json` ([ports](ports.md)).
`boot.el2` carries only **packaging and the device RAM map** — the stage's build artifacts, the packaging mode,
`payload_size`, and the device `reserved[]` regions — never the entry-point ABI, which comes from this contract.
A port without `boot.el2` is a one-image device (the boot chain hands EL2 to the kernel directly, e.g. the nio).

## Conformance

- The build's nesting/dtb helpers read `initrd_base` (and the dtb requirements) from `el2-contract.json`
  (`mothership.bootimage`), so the magic numbers live in one place.
- An el2 repo vendors a pinned copy of `el2-contract.json` and generates its load/entry constants from it (e.g.
  the Polaris `autolaunch` includes a generated `contract.h` instead of its old hand-written "SHARED CONTRACT"
  block), and states in its README which contract version it implements.
- A port may pin the sha256 of any el2 deploy artifact in `boot.el2.sha256` (`{basename: hex}`); the build fails
  on a mismatch, and since `port.json` is in the boot stamp, a changed binary then invalidates stale handle-test
  results. A source-built artifact that isn't reproducible (e.g. Polaris's `autolaunch`) can't be pinned this
  way — so a change to it will **not** invalidate that phone's handle results; pin the stage-1 kernel and splash
  (both prebuilt) at least.
