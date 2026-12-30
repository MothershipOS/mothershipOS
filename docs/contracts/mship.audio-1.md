# mship.audio 1.x

The phone's audio devices as the guest's own sound devices, one per phone device, so the guest's audio stack routes
between them natively, as on the phone (Android's audio policy: earpiece for calls, the wired headset while it is
plugged in, the speaker for media; a Linux desktop: its own output/input selection). The host keeps the amplifiers,
the codec, the drivers, the [speaker protection](#protection) and the mixing with the host's own sounds.

Four handles, each exclusive (one VM holds it at a time) and lent separately:

| Handle | Group | The phone's device |
|---|---|---|
| `audio:speaker` | `speaker` | the loudspeaker |
| `audio:earpiece` | `earpiece` | the earpiece |
| `audio:headset` | `headset` | the 3.5 mm jack: headphones, headset mic and the jack's plug state |
| `audio:mic` | `microphone` | the built-in microphones (main and back) |

- **Works:** in PixelOS, playback and capture on the speaker, earpiece, headset and mics with Android's own routing;
  each of the four groups can be lent and taken back while the VM runs.
- **Needs work:** earpiece and headphones share one codec path on the nio (as stock): the host plays whichever the
  jack selects, and the guest's other one of the two is not heard meanwhile. Same for the main and the headset mic
  (one ADC).
- **Needs work:** protection (1.1) runs in tests with simulated phones and drivers; on no phone yet.
- **Not implemented:** call audio (voice runs in the modem's DSP on the nio); Bluetooth or USB audio for VMs.

## Guest view
- **Device:** one virtio-snd device (the platform says how; `cuttlefish-arm64`: a vhost-user sound device) with six
  PCM streams, each its own PCM device (the stream's `hda_fn_nid` = its index), in this fixed order:

  | PCM | Direction | Device |
  |---|---|---|
  | 0 | playback | speaker |
  | 1 | playback | earpiece |
  | 2 | playback | wired headset / headphones |
  | 3 | capture | built-in microphone (main, bottom) |
  | 4 | capture | back microphone |
  | 5 | capture | wired headset microphone |

  A phone without one of these devices still has the stream (it stays empty).
- **Jacks:** the headset jack, twice: as two virtio-snd jacks (headphone on PCM 2, microphone on PCM 5; HDA pin
  configurations: headphone out / mic in, 1/8" jack, presence detect; VIRTIO_SND_EVT_JACK_CONNECTED / DISCONNECTED),
  which Linux's virtio-snd driver makes phantom jacks (ALSA controls only); and as input switches
  (SW_HEADPHONE_INSERT, SW_MICROPHONE_INSERT) of a virtio-input switches device, which Android's wired accessory
  handling and desktop sessions use. Both follow the phone's jack while the VM holds `audio:headset`.
- **Formats:** what virtio-snd negotiates; the host converts. The host mixes at 48 kHz.
- **Timing:** a stream's buffers complete as the device plays / records them (real time), whether or not the handle
  is held. The host's sound graph runs in cycles of at least 512 frames (10.7 ms; `50-mothership.conf` in PipeWire's
  configuration), also when a guest asks for shorter periods: below that the phones don't keep up while a VM runs.
- **No negotiation message:** the device only; the manifest slot pins the version.

- **State** (`state <vm> <handle>`, read every 3 s): `lent` until the VM's node of the device is linked to the phone's (or
  while that isn't there: earpiece and headphones follow the jack), then `ready` (headset: also with nothing plugged in),
  `working` once the guest had the PCM open and PipeWire ran it since the attach.

## Protection
A speaker can be destroyed by what is played on it, in a second. So no output with a transducer in the phone plays without an
answer to what protects it, and without that being true at that moment. Missing, wrong or unknown is no sound, with the reason; never a
default.

**The answer** is part of the output in the port's `/etc/mothership/audio.json` (template: [audio.json.example](../audio.json.example)):

| `kind` | Protected by | State read from |
|---|---|---|
| `smart_amp` | the amplifier's own DSP, from the current and voltage it measures | `state`: a read-only ALSA control with the items `Off`, `Ready`, `Active` |
| `audio_dsp` | a module in the audio DSP, from the amplifier's current and voltage | the same |
| `fixed_limit` | a path that can't drive the part beyond what it stands | `limits`: ALSA controls, each with the highest value the kernel may offer; in force while it offers no more |
| `none` | nothing (`why`) | the output isn't offered, and has no node and no place in the UCM profile |

- `gate`: the kernel patch (`patch`, and the `option` that builds it) that keeps the output silent without its protection. **Every port needs
  one:** a program that opens the sound card itself goes past mship-audio, and the gate has to hold for it too, in every format, and
  while no service runs. Only a fixed limit may name `hardware` instead: why no setting drives the part harder.
- `evidence`: `doc` (a heading in the port's documents), `note`, and `basis`: `written` (not proven on the phone; `note` says what is open),
  `vendor` (the maker drives the same part with the same limit) or `measured` (on this phone; what and when). A fixed limit for VMs needs
  `vendor` or `measured`, because nothing watches it.
- `Off`: nothing can play. `Ready`: nothing plays; the next start is checked. `Active`: it protects what plays now.
- An output with a plug (`headphones`) says `"protection": "external"`; its UCM device needs a `JackControl`. Bluetooth, USB and
  DisplayPort aren't in the file and need nothing.
- `host_only`: a transducer only the host drives (an ultrasound emitter): `pcm` and `protection`, by the same rules; here a fixed limit may be
  `written`. Its program asks `mship_core::protection` before each start.

**While it runs**, mship-audio asks the kernel before it links a VM, every 2 s while something plays and every 15 s else. State `Off`: the VM's
stream goes to silence, its state is `refused` with the reason, and the sink is mute for the host too. It opens again when the state is back, after
30 s at the earliest, twice as long each further time. A sink of the phone's sound card that `audio.json` doesn't name is always mute.
mship-audio alone decides on the mute of these sinks.

**What stops a port that forgets it:** the build (`yocto/meta-mothership/lib/mothership/protection.py`; `--ignore-handles` doesn't help), then
the service (the handle isn't offered), then `mship check`, then the handle tests of the class `audio` (`protection:`, `speaker:`, `earpiece:`). An
output whose basis is `written` keeps the test "its protection was measured" open for a person, and with it a release.

## Caps
- `devices`: the handles the phone has (nio: speaker, earpiece, headset, mic).
- `protection` (1.1; outputs): `kind` (or `external`), `basis`, `state`: `off` or `ready`. Whether it is active: the service's `status`.

## Attached / empty
- **Empty (handle not held):** its streams exist and run in real time; playback is not heard, capture delivers
  silence; for `audio:headset` the jacks read unplugged.
- **Attach:** the guest's streams reach the device at once (a stream already playing included); `audio:headset`
  reports the jack's current state (an event if plugged in).
- **Release (any reason):** that device goes silent for the guest at once (capture: silence); for `audio:headset` the
  jacks report unplugged. Streams stay open and keep running in real time.
- **Host default afterwards:** the device serves the host's own sounds.

**History:** 1.0 (2026.1) initial. 1.1 (2026.1): protection. The guest's side is the same: a VM made for 1.0 has sound as before.

**Implementation:** the launcher (`audio_slot()` in `crates/mship-launch/src/main.rs`) starts per VM one PipeWire node
per stream, `mship-vm-<vm>.<speaker|earpiece|headset|mic|backmic|headsetmic>` (pw-loopbacks: sinks whose output
`.out`, sources whose input `-in`, mship-audio links; the phone side is passive, so a device only runs while the guest
uses it), and `vhost-device-sound --backend alsa` with `MSHIP_SOUND_STREAMS=out,out,out,in,in,in` and
`MSHIP_SOUND_JACKS=2:hp,5:mic` (mothershipOS's patches, `host/vm-sound/patches`: 0013 streams and jacks; 0011 completion when
played; 0012 device open only while in use; 0015 room in the queues for all streams at once, 0016 playback after an underrun, 0017 streams that don't wait for each other, 0018 jack events without a kick,
0019 playback while the phone's output starts, 0020 a device buffer as large as the guest's,
0021 a stream's commands on their own thread, 0022 silence in real time, 2 s at most, while the microphone delivers nothing; 0006–0010 PipeWire fixes and
tracing, `MSHIP_SOUND_TRACE=1`). The
backend's PCM `mship_pcm<n>` is the PipeWire plugin with that stream's node (`<vm dir>/audio/.asoundrc`); the jack
state comes from `<vm dir>/audio/jacks` (`hp=0|1 mic=0|1`), which the launcher also serves as the switches device
(crosvm `--input=switches`, `<vm dir>/jack.sock`). `mship-audio` (`crates/mship-devices/src/bin/audio.rs`,
`mship-audio.service`) links the nodes to the phone's devices the VM holds, else to the null sink `mship-silence` (inputs:
the monitor of `mship-no-input`, which nothing plays into); writes the jack state for the headset holder; and makes the host's own routing follow the jack
(card profile: headphones/earpiece, headset mic/built-in mics). Devices: `/etc/mothership/audio.json` (`speaker`,
`earpiece`, `headphones`, each with `node` and `protection`; `mic` (stereo: main, back), `headset_mic`; `host_only`). Control socket `/run/mothership/audio.sock`
(`attach <vm> <handle>`, `detach <vm> [reason] <handle>`, `state <vm> <handle>`, `status`), mothershipd groups `speaker`, `earpiece`,
`headset`, `microphone` (lent while the VM runs). Guest side (PixelOS): the stock AIDL audio HAL with its device list
extended to these devices and PCMs, and Android's wired-accessory handling on input switches
(`pixelOS_16_VM/docs/android-vm.md`). The nio's devices: `devices/nio/docs/audio.md`.
