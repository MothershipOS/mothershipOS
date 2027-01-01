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
| Virtual machines | Works | Works |
| Screen | Works | Works |
| GPU in a VM | Works | Works |
| Touch | Works | Works |
| Wi-Fi | Works, but see below | Works |
| Bluetooth | Works | Works |
| Mobile data, SMS | Works | Works |
| Calls with sound | Not implemented | Works, but see below |
| Speaker, microphones | Works | Works |
| Cameras | Works | Works |
| Video decoding | Works | Not verified |
| Charging | Works | Needs work |
| Sensors | Works | Needs work |
| Location | Needs work | Needs work |
| Fingerprint | Needs work | Not implemented |
| NFC (reading tags) | Not verified | Not verified |
| Vibration | Not verified | Not verified |
| USB devices for VMs | Works | Not verified |
| Sleep with PixelOS running, alarms wake it | Works | Works |
| Messages over Wi-Fi wake it | Needs work, off by default | Not verified, off by default |
| Battery use asleep | Needs work | Needs work |

- **Broken:** when the nio's Wi-Fi firmware crashes, Wi-Fi is gone until a restart.
- **Needs work:** the Mi MIX 2S has no proximity sensor and no headset in calls yet; waking on a call or an SMS and emergency
  calls are not tested.
- **Needs work:** asleep, neither phone's chip reaches its deepest sleep state.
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

How the images get onto a phone is in that phone's `docs/boot.md`.

VMs are installed on the phone itself, from its store ([VM packages](docs/vm-packages.md)).

## Support a new device

1. **Know the way back** before you write anything to the phone: back up its original images.
2. **Choose the way to boot**, by whether the phone checks who signed its hypervisor.
3. **Add a folder** in `devices/`. `./build` finds it by itself.
4. **Say what hardware it has**, from the list in [`handles.json`](handles.json). What each entry promises a VM: [contracts](docs/contracts/README.md).
5. **Test it**, from the first start to every piece of hardware in a VM.

Each step with its commands: [Support a new device](docs/new-device.md).

## How the repositories fit together

- **mothershipOS**, this one: the system itself, the contracts, and the version of the stock kernel.
- **One per phone**, called a port, in `devices/`: [nio](https://github.com/MothershipOS/motorola_nio),
  [polaris](https://github.com/MothershipOS/xiaomi_polaris) (the Mi MIX 2S).
- **One per chip that needs a first Linux**, in `el2/` ([what it must do](docs/el2-contract.md)).
- **One per VM**, next to this one: [Android](https://github.com/MothershipOS/pixelOS_17_VM),
  [Ubuntu](https://github.com/MothershipOS/ubuntu_26.04_desktop_VM). The [VM store](https://github.com/MothershipOS/vmstore)
  serves finished ones.

## Read more

- **How it works inside:** [architecture](docs/architecture.md), [lending hardware](docs/hardware-handles.md)
- **Working on it:** [development](docs/dev-workflow.md), [phones](docs/ports.md), [a new phone](docs/new-device.md), [kernel](kernel/README.md),
  [images](yocto/README.md), [guest drivers](guest/README.md)
- **Linux on Snapdragon hardware:** the [nio's notes](https://github.com/MothershipOS/motorola_nio/tree/main/docs) on its
  modem, cameras, audio, video and more, with what failed and why
- **Android on real hardware:** [the Android VM](https://github.com/MothershipOS/pixelOS_17_VM/blob/main/docs/android-vm.md)
- **For AI agents:** [llms.txt](llms.txt), a map of the whole project

Reuse anything here. A new phone or a new VM is the contribution that helps most.
