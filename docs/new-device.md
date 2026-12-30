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
- `rootfs/etc/mothership/audio.json`: the sound devices, and what protects each speaker (below).
- `rootfs/etc/mothership/device.json`: the screen, the keys, and which hardware there is: `true`, or why
  not, in words for the user. A missing handle without such a reason stops the build.

### The speakers

A speaker that gets too much burns out, in a second and for good. The phone's maker prevents that with an amplifier that measures the
speaker, with a program in the audio chip, or with a limit. Your kernel has to do the same, and you have to say how:

1. **Find out how the maker does it:** the amplifier in the device tree, its firmware, `mixer_paths.xml`.
2. **Write the gate in the kernel:** the driver keeps the speaker off until the protection is loaded and answers, for every program. It says so in a
   read-only control `Speaker Protection` with `Off`, `Ready` and `Active`. To copy from: `devices/polaris` patch 0070 (the amplifier
   protects), `devices/nio` patch 0047 (the audio chip protects).
3. **Say it:** copy [`audio.json.example`](audio.json.example) to `rootfs/etc/mothership/audio.json` and replace every `TODO`. What the fields mean:
   [the contract](contracts/mship.audio-1.md#protection). You don't know yet? Then `"kind": "none"` with the reason; the speaker isn't offered.
4. **Write down what isn't proven:** `"basis": "written"` until you measured on the phone that the protection limits. Start with silence, then
   very quiet, then louder in steps.

If you leave something out, `./build` stops and names it. If it isn't true on the running phone, the speaker stays silent and `mship check`
says why.

### What wakes it

A sleeping phone has to wake for alarms, the power key and messages, or they come late or never. Say for each what is true, in `device.json`:

```json
"wake": {
  "alarm": true,
  "key": true,
  "touch": "a double tap hasn't been shown to wake it",
  "network": "Wi-Fi hasn't been shown to wake it",
  "call": "the modem hasn't been shown to wake it"
}
```

Start with every answer in words. For an alarm the phone needs a real-time clock whose driver can wake it: `cat /sys/class/rtc/rtc*/device/power/wakeup` says
`enabled`. Then try it: `rtcwake -m freeze -s 30`, always with an alarm set before the phone sleeps. Write `true` only for what woke
it. While `alarm` isn't `true`, the phone stays awake whenever a sleeping VM has an alarm. The meaning of each:
[hardware-handles.md](hardware-handles.md#2c-what-wakes-the-phone).

## 4. Test it, in this order

1. **It builds.** `./build <device>-el2`, or `-uboot`.
2. **It starts.** For `-el2`, run `fastboot boot boot.img`, which writes nothing. For `-uboot`, use a spare slot; you also need
   a U-Boot for this phone, which `./build` doesn't make.
3. **The PC reaches it.** Connect USB and give the PC's side the address 10.42.0.1. `mship-dev sh 'uname -a'` answers.
4. **It can run VMs.** `mship-dev sh 'dmesg | grep "started at EL"; ls /dev/kvm'` shows EL2 and `/dev/kvm`.
5. **Screen, touch and buttons react.** Try them by hand.
6. **Nothing is missing.** `mship-dev sh 'mship check'` reports no errors.
7. **The phone starts by itself.** Its data partition is an ext4 labelled `mship-data` (making it erases what was there).
   `mship-dev install` puts the images on it and writes the boot partition; for `-el2` only after step 2.
8. **Every handle works in a VM:**
   ```
   cargo xtask handle-test       # build the tests
   mship-dev handles install     # put them on the phone
   mship-dev handles run
   ```
9. **It is ready for a release.** `./build <target> --release` succeeds only if the handle tests passed.

Everything a port contains, and a checklist: [ports.md](ports.md#adding-a-device).
