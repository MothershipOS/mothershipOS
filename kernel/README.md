# The kernel

One stock kernel for every phone, unmodified. Everything that changes it is the phone's.

| Path | What |
|---|---|
| `sources.lock.json` | the pinned source (7.3 LTS): `linux.version`, `url`, `sha256` |
| `configs/common.config` | options of the stock kernel that mothershipOS needs on every phone |

| Path in `devices/<device>/kernel/` | What |
|---|---|
| `patches/*.patch` | applied in name order to the stock source |
| `drivers/*.c` | modules outside the kernel tree, built if port.json `kernel.modules` names them |
| `configs/<device>-host.config` | the phone's options, with the resolved `<device>-host.defconfig` next to it for review |
| `configs/stage1.config` | polaris: the options of its first boot stage's kernel ([el2](../docs/el2-contract.md)), built from the same source and patches |

A phone without `patches/` or `drivers/` runs the stock kernel. A phone gets only its own patches.

## Adding a patch

- Put it in `devices/<device>/kernel/patches` as `NNNN-<subject>.patch`, `NNNN` the next number no phone uses. Say why
  in its header; it must apply with `git apply`, without fuzz, after the ones before it.
- A patch two phones need is in both folders: an identical copy with the same name. When it changes, change both. Today:
  0002, 0035, 0036, 0054.
- An option it brings goes into the fragment of each phone that has the patch, not into `common.config`.

## Adding an option

- **For every phone:** `configs/common.config`, if the stock kernel has it.
- **For one phone:** its `<device>-host.config`. It can't set an option otherwise than `common.config` does: that
  stops the build.

Every request is checked against the resolved `.config`; an unmet one stops the build. After a change, check each
phone (`cargo xtask host-kernel`, `MSHIP_PORT=<device> cargo xtask host-kernel`) and take over its resolved
`defconfig` (`target/host-kernel/build/defconfig` for the nio, `target/<device>/host-kernel/build/defconfig` for the
others).
