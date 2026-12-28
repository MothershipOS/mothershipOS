# The host kernel

One kernel source for every phone. Each phone gets its own kernel, built from it with the shared options and its own
(`MSHIP_PORT`, [ports](../docs/ports.md)).

| Path | What |
|---|---|
| `sources.lock.json` | the pinned source (6.18 LTS): `linux.version`, `url`, `sha256` |
| `patches/*.patch` | one series, applied in name order to the pristine source for every phone |
| `configs/common.config` | the options every phone gets |
| `drivers/*.c` | modules outside the kernel tree, built only for phones that name them in port.json `kernel.modules` |

The phone's own options are in `devices/<device>/kernel/configs/<device>-host.config`, with the resolved
`<device>-host.defconfig` next to it for review.

## Adding a patch

- Name it `NNNN-<subject>.patch`, `NNNN` the next free number, whichever phone needs it. Say why in its header; it
  must apply with `git apply` after the ones before it.
- Every phone gets it. A patch that only one phone needs is gated by a device tree property or compatible, or by its
  Kconfig option.
- A new Kconfig option it brings is switched on in `common.config` or in the phones' fragments.

Drivers belong here as patches. A module in `drivers/` is for one that stays outside the tree: add `<name>.c` and
list `<name>` in the phone's port.json `kernel.modules`.

**To check on the phones:** four patches made for one phone change the other too. The nio starts with 0052 (WLED
without CABC), 0053 (the bootloader's display timing stopped) and 0054 (the power key's settled level); what they change
wasn't looked at there. Not tried on polaris: 0018 (the choice of display mixers).

## Adding an option

- **For every phone:** `configs/common.config`.
- **For one phone:** its `<device>-host.config`. It can't set an option otherwise than `common.config` does: that
  stops the build.

Every request is checked against the resolved `.config`; an unmet one stops the build. After a change, check each
phone (`cargo xtask host-kernel`, `MSHIP_PORT=<device> cargo xtask host-kernel`) and take over its resolved
`defconfig` (`target/host-kernel/build/defconfig` for the nio, `target/<device>/host-kernel/build/defconfig` for the
others).
