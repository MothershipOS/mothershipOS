# mship.nfc 1.x

Native NFC reading: the guest's own NFC stack (tag dispatch, apps, settings UI) finds, reads and writes tags with the
phone's NFC controller, at the NCI level. The host keeps the chip, its power, firmware, RF tuning and secure element.
Handle `nfc:0` (group `nfc`), exclusive: one VM at a time; while no VM holds it the chip is off.

- **Works** (nio with PixelOS 17, PN557): Android turns NFC on, polls with the phone's chip while its screen is on and
  unlocked; taking the handle turns the chip off at once, giving it back polls again, the guest's stack isn't restarted.
- **Needs work:** nothing is verified with a tag, nor with a VM on a phone whose chip speaks NCI 1.0 (polaris).
- **Not implemented:**
  - Card emulation (see [What a guest can't do](#what-a-guest-cant-do)).
  - MIFARE Classic: such a tag is found, its sectors can't be read.
  - An `efi-virt-arm64` slot (planned: a virtio-console port named `mship.nfc`). Mainline Linux has the guest side
    except for one piece: `virtual_ncidev` (`/dev/virtual_nci`) makes an `nfc0` of an NCI stream, which neard uses, but
    something has to carry the packets between it and the port.

## Why NCI over a console
Two ways were weighed. **Raw NCI over a virtio console:** NCI is the standard between a host and any NFC controller,
Android's stack speaks nothing else, and the PixelOS image already contains the driver for it (Cuttlefish's NFC HAL on
`/dev/hvc12`), so no guest code is ours. **An own message protocol over vsock** ("tag found", "send this to the tag")
would be smaller and safe by construction, but every guest would need a driver that turns it back into NCI, because no
stack accepts tags from anywhere else. Raw NCI wins, with one change: the guest doesn't talk to the chip. The host
answers as an NFC controller of its own and runs the chip behind it. That gives the filter (what isn't forwarded
doesn't exist), an empty slot that answers (Android's stack takes an unanswered command for a crash and gives up), and
attach and release without restarting the guest's stack.

## Guest view
- **Transport:** one virtio-console port (the platform says which; `cuttlefish-arm64`: port 12, `/dev/hvc12`) carrying
  NCI packets back to back: 3 header bytes, the third is the payload's length, then the payload (NFC Forum NCI 2.0).
  The guest opens it in raw mode.
- **Guest driver:** none of ours. Android: the NFC HAL Cuttlefish ships (`com.google.cf.nfc`).
- **Controller:** always the same one, on every phone and whether the slot is empty or not: NCI 2.0, no manufacturer,
  RF interfaces Frame, ISO-DEP and NFC-DEP, no NFCEE. A phone's chip that speaks NCI 1.0 is translated.
- **HCI network:** there (CORE_INIT feature, static connection 1, packets of 255, one credit) and empty: the host answers
  its administration, and its only hosts are the controller and the guest. Android doesn't finish turning NFC on without
  one.
- **No negotiation message:** NCI has no hello. Versions are pinned by the manifest slot; 1.x additions can only be
  ones the guest finds through NCI itself (CORE_INIT features, Android's GET_CAPS).

| The guest sends | What happens |
|---|---|
| CORE_RESET, CORE_INIT, CORE_SET_POWER_SUB_STATE | answered by the host; a reset also turns RF off |
| CORE_SET_CONFIG, CORE_GET_CONFIG | kept by the host; the standard poll parameters (ids below 0x30) also reach the chip |
| RF_DISCOVER_MAP | standard protocols and interfaces, poll mode, reach the chip |
| RF_DISCOVER | poll A, B, F and V reach the chip; listen modes are accepted and never activate |
| RF_DISCOVER_SELECT, RF_DEACTIVATE, RF_T3T_POLLING, RF_PARAMETER_UPDATE, ISO-DEP presence check, data on the RF connection | the chip's, while it polls or a tag is active |
| listen mode routing | accepted, without effect |
| NFCEE_DISCOVER | no NFCEE |
| data on the HCI connection | answered by the host: session, whitelist, host list, admin pipe; no other pipe can be made |
| anything else, every proprietary command | an error answer; nothing reaches the chip (Android's GET_CAPS: no capabilities) |

From the chip only discovery, activation, deactivation, credits, errors, tag answers and data reach the guest.
Proprietary protocol numbers become 0 (undetermined).

## What a guest can't do
The list above is an allowlist, so these don't exist for a guest:
- **Firmware download:** needs a pin of the chip, which the host's kernel driver holds low, and proprietary frames.
- **The chip's EEPROM** (RF tuning, clock and supply settings): written by proprietary configuration ids (0xA0xx).
- **The secure element and the SIM's NFC:** NFCEE commands, the chip's HCI network and the connections to them.
- **Card emulation**, also without the secure element: a VM that answers readers with the phone lying around, screen
  off, is a decision for the person, not something a guest image gets by asking. It would come as an opt-in minor
  version (routes to the guest only) and needs the reader's field to wake the phone.
A tag in the field is the guest's to read and write while it holds the handle. Tag contents and numbers are in no log
and no status.

## Caps
`technologies` (`nfc-a`, `nfc-b`, `nfc-f`, `nfc-v`), `modes` (`reader`) in the handle descriptor.

## Attached / empty
- **Empty:** the controller answers everything and never finds a tag. The guest's NFC can be on.
- **Attach:** the chip is powered and reset, gets the guest's configuration and starts polling if the guest polls.
  Nothing from before the attach reaches the guest; its stack isn't restarted.
- **Release (any reason):** the chip loses its power at once, so its field is off without the guest's help. If a tag was
  active the guest gets RF_DEACTIVATE_NTF (discovery, RF link loss): for its apps the tag was taken away. An exchange in
  progress isn't completed.
- **Host default afterwards:** off. The host has no use of its own for it.
- **Chip fault:** as a release and an attach; retried after 1 s, up to 30 s apart.

## Power, sleep and wake
- The chip has power only while the VM holding it polls or has a tag, and 5 s longer.
- **NFC wakes nothing.** Android switches polling off (CON_DISCOVERY_PARAM) when its screen goes off or, by its default, is
  locked, so before it suspends. If the phone suspends while a guest still polls, the kernel driver cuts the chip's power
  for the sleep; after it the chip starts again at once, with the guest's settings; a tag that was active is reported gone.

**History:** 1.0 (2026.1) initial.

**Implementation:** host `mship-nfc` (`crates/mship-devices/src/bin/nfc/`, `mship-nfc.service`): `nfcc.rs` is the
controller the guest sees, one per VM with the slot; the chip is `/dev/nci0`, whole NCI packets from the kernel driver
`mship_nci` (`devices/<device>/kernel/drivers/mship_nci.c`; closing it cuts the chip's VEN, also when the service dies).
Mainline's `nxp-nci` isn't used: it gives the chip to the kernel's own stack, which has no raw channel like Bluetooth's.
The VM's stream is `/run/mothership/nfc/<vm>.sock`, relayed by `mship-launch` to `<vm dir>/slot-nfc.sock` for the VM's
whole life; `<vm>.state` next to it keeps what the guest configured over a restart of the service. Control socket
`/run/mothership/nfc.sock` (`attach <vm>`, `detach <vm> [reason]`, `state <vm>`, `status`), used by mothershipd (group
`nfc`, lent while the VM runs). The port says `hardware.nfc` in its device.json.
