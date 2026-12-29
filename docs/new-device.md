# Support a new device

> **Before you write anything to a phone, know the way back.** Back up its original images, and find out how it is
> rescued when it no longer starts. Until then, only start images from RAM.

The commands below use this shortcut:

```
export MSHIP_PORT=<device>
alias mship-dev='cargo run -q -p mship-dev --'
```

## 1. Choose the way to boot

Many phones have a key burned into fuses in the chip and refuse a hypervisor that isn't signed with it. To ask the phone, put
it into EDL, the chip's emergency mode, and run `mship-dev edl --info`. It only reads.

- **The key hash is all zeros:** no key is burned in. `<device>-uboot` should work.
- **Anything else, or no answer:** use `<device>-el2`.

Never find out by flashing a hypervisor: a phone that refuses it no longer starts.

## 2. Add the device

Create `devices/<device>/` with a `port.json`; `./build` then lists it. Its kernel is the stock one plus the patches, drivers
and options you put in `devices/<device>/kernel/`. The files it needs: [adding a device](ports.md#adding-a-device).

## 3. Describe its hardware

Each piece of hardware a VM can use is called a **handle**, for example `touch:panel0`. What a VM can expect from it is its
**contract**.

- [`handles.json`](../handles.json) lists the handles every phone must answer for.
- [`docs/contracts/`](contracts/README.md) describes the contracts.

Your answers go into `devices/<device>/`:

- `handles.json`: the driver behind each handle.
- `rootfs/etc/mothership/device.json`: the screen, the keys, and which hardware there is.
- `yocto/known-gaps.json`: the handles that are missing, and why. Any other missing handle stops the build.

## 4. Test it, in this order

1. **It builds.** `./build <device>-el2`, or `-uboot`.
2. **It starts.** For `-el2`, run `fastboot boot boot.img`, which writes nothing. For `-uboot`, use a spare slot; you also need
   a U-Boot for this phone, which `./build` doesn't make.
3. **The PC reaches it.** Connect USB and give the PC's side the address 10.42.0.1. `mship-dev sh 'uname -a'` answers.
4. **It can run VMs.** `mship-dev sh 'dmesg | grep "started at EL"; ls /dev/kvm'` shows EL2 and `/dev/kvm`.
5. **Screen, touch and buttons react.** Try them by hand.
6. **Nothing is missing.** `mship-dev sh 'mship check'` reports no errors.
7. **Every handle works in a VM.** This needs a writable system, not the read-only images:
   ```
   cargo xtask handle-test       # build the tests
   mship-dev handles install     # put them on the phone
   mship-dev handles run
   ```
8. **It is ready for a release.** `./build <target> --release` succeeds only if the handle tests passed.

Everything a port contains, and a checklist: [ports.md](ports.md#adding-a-device).
