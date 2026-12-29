<h1 align="center"><img src="docs/brand/logo-panel.svg" alt="mothershipOS" width="420"></h1>

**mothershipOS runs whole operating systems on a phone, such as Android and desktop Linux, each in its own virtual machine
(VM).**

- **They use the real phone.** mothershipOS lends a VM the screen, touch, cameras, Wi-Fi or modem, and takes them back.
- **Any VM, any supported phone.** A VM is built once, with no phone's drivers in it. A phone is supported once, for all VMs.
- **Two phones today:** Motorola nio and Xiaomi Mi MIX 2S ([what works](#what-works), [add yours](#support-a-new-device)).

<p align="center"><img src="docs/layers.svg" width="640" alt="Three layers: virtual machines on top, mothershipOS in the middle, the phone at the bottom. Any VM fits on top, any supported phone below."></p>

## How it boots

<img src="docs/boot-paths.svg" width="100%" alt="The two ways to boot. device-uboot: the vendor firmware starts U-Boot at EL2 in place of the vendor's hypervisor, and U-Boot starts mothershipOS there. device-el2: the vendor's hypervisor and unlocked bootloader start a small first Linux at EL1, which takes EL2 and starts mothershipOS there. The VMs run at EL1 in both.">

## What works

| | Motorola nio | Xiaomi Mi MIX 2S |
|---|---|---|
| Virtual machines | Works | Works with Ubuntu |
| Screen | Works | Works |
| GPU in a VM | Works | Works |
| Touch | Works | Not verified |
| Wi-Fi | Works, but see below | Not verified |
| Bluetooth | Works | Not verified |
| Mobile data, SMS | Works | Needs work |
| Sound of calls | Not implemented | Not implemented |
| Speaker, microphones | Works | Not implemented |
| Cameras | Works | Not implemented |
| Video decoding | Works | Not verified |
| Charging | Works | Needs work |
| Sensors | Works | Needs work |
| Location | Needs work | Not implemented |
| Fingerprint | Needs work | Not implemented |
| USB devices for VMs | Works | Not implemented |

- **Broken:** when the nio's Wi-Fi firmware crashes, Wi-Fi is gone until a restart.
- **Not verified:** the nio with the current kernel, Linux 7.3; Android on the Mi MIX 2S.
- **Not implemented:** a release ([what is missing](docs/compat.md)).

Details per phone: [nio](https://github.com/MothershipOS/motorola_nio/blob/main/README.md),
[Mi MIX 2S](https://github.com/MothershipOS/xiaomi_polaris/blob/main/README.md).

## Build it

You need Docker and about 60 GB of disk space.

```
git submodule update --init    # fetch the phones' folders
./build                        # list what can be built
./build polaris-el2            # build the images for one phone
```

Getting the images onto a phone differs per phone; its `docs/boot.md` says how. The nio can't
start the read-only system images yet and uses only the boot image from here ([its system](docs/dev-workflow.md#host-userspace)).

A VM is installed on the phone itself, from
the store in its interface or with `mship-system vm-install` ([VM packages](docs/vm-packages.md)).

## Support a new device

> **Before you write anything to a phone, know the way back.** Back up its original images, and find out how it is
> rescued when it no longer starts. Until then, only start images from RAM.

The commands below use this shortcut:

```
export MSHIP_PORT=<device>
alias mship-dev='cargo run -q -p mship-dev --'
```

### 1. Choose the way to boot

Many phones have a key burned into fuses in the chip and refuse a hypervisor that isn't signed with it. To ask the phone, put
it into EDL, the chip's emergency mode, and run `mship-dev edl --info`. It only reads.

- **The key hash is all zeros:** no key is burned in. `<device>-uboot` should work.
- **Anything else, or no answer:** use `<device>-el2`.

Never find out by flashing a hypervisor: a phone that refuses it no longer starts.

### 2. Add the device

Create `devices/<device>/` with a `port.json`; `./build` then lists it. Its kernel is the stock one plus the patches, drivers
and options you put in `devices/<device>/kernel/`. The files it needs: [adding a device](docs/ports.md#adding-a-device).

### 3. Describe its hardware

Each piece of hardware a VM can use is called a **handle**, for example `touch:panel0`. What a VM can expect from it is its
**contract**.

- [`handles.json`](handles.json) lists the handles every phone must answer for.
- [`docs/contracts/`](docs/contracts/README.md) describes the contracts.

Your answers go into `devices/<device>/`:

- `handles.json`: the driver behind each handle.
- `rootfs/etc/mothership/device.json`: the screen, the keys, and which hardware there is.
- `yocto/known-gaps.json`: the handles that are missing, and why. Any other missing handle stops the build.

### 4. Test it, in this order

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

## How the repositories fit together

- **mothershipOS**, this one: the system itself, the contracts, and the version of the stock kernel.
- **One per phone**, called a port, in `devices/`: [nio](https://github.com/MothershipOS/motorola_nio),
  [polaris](https://github.com/MothershipOS/xiaomi_polaris) (the Mi MIX 2S).
- **One per chip that needs a first Linux**, in `el2/` ([what it must do](docs/el2-contract.md)).
- **One per VM**, next to this one: [Android](https://github.com/MothershipOS/pixelOS_16_VM),
  [Ubuntu](https://github.com/MothershipOS/ubuntu_26.04_desktop_VM). The [VM store](https://github.com/MothershipOS/vmstore)
  serves finished ones.

## Read more

- **How it works inside:** [architecture](docs/architecture.md), [lending hardware](docs/hardware-handles.md)
- **Working on it:** [development](docs/dev-workflow.md), [phones](docs/ports.md), [kernel](kernel/README.md),
  [images](yocto/README.md), [guest drivers](guest/README.md)
- **Linux on Snapdragon hardware:** the [nio's notes](https://github.com/MothershipOS/motorola_nio/tree/main/docs) on its
  modem, cameras, audio, video and more, with what failed and why
- **Android on real hardware:** [the Android VM](https://github.com/MothershipOS/pixelOS_16_VM/blob/main/docs/android-vm.md)
- **For AI agents:** [llms.txt](llms.txt), a map of the whole project

Reuse anything here. A new phone or a new VM is the contribution that helps most.
