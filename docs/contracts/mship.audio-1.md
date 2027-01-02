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
- **Needs work:** [call audio](#calls) (1.2): speech both ways, mute, the speaker button and the volume work in calls of PixelOS 17 on the polaris; the far end's echo isn't judged. Tested only on a PC:
  the silent microphones, the return of the sound after a call and the tones.
- **Not implemented:** call audio on the nio (no speech path: `devices/nio/docs/voice.md`), on a headset, and for VMs without the call
  controls; Bluetooth or USB audio for VMs.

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
- **Call controls (1.2):** two ALSA controls on the device (VIRTIO_SND_F_CTLS): `Capture Switch` (boolean, 1 = the microphone is heard) and
  `Voice Playback Volume` (0 to 100). They say how the user wants a phone call and change nothing in the guest's own streams.
  A third one, `Playback Kinds` (bits: 1 media, 2 notification, 4 alarm, 8 ringtone), says what plays in the guest now, for the [tones](#tones-in-a-call).
  A guest without it has no tones for its alarms and notifications.
- **Android's call volume** has 11 steps (its slider has 15 positions, as many as for Bluetooth; some share a step). They reach the control as 1, 10, 20, ... 100: a phone with 11 levels has one level for each.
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

**While it runs**, mship-audio asks the kernel before it links a VM, at least every 2 s while something plays and every 15 s else. State `Off`: the VM's
stream goes to silence, its state is `refused` with the reason, and the sink is mute for the host too. It opens again when the state is back, after
30 s at the earliest, twice as long each further time. A sink of the phone's sound card that `audio.json` doesn't name is always mute.
mship-audio alone decides on the mute of these sinks.

**What stops a port that forgets it:** the build (`yocto/meta-mothership/lib/mothership/protection.py`; `--ignore-handles` doesn't help), then
the service (the handle isn't offered), then `mship check`, then the handle tests of the class `audio` (`protection:`, `speaker:`, `earpiece:`). An
output whose basis is `written` keeps the test "its protection was measured" open for a person, and with it a release.

## Calls
The speech of a phone call runs between the modem and the audio DSP. It passes neither the host's sound graph nor the VM. The guest only says
what its user wants:

| | From |
|---|---|
| output | the playback PCM its call stream runs on: 0 speaker, 1 earpiece. The earpiece until one was seen; a stream that is on the speaker from the start counts after 3 s, as it may be the ringtone |
| mute | `Capture Switch` |
| volume | `Voice Playback Volume` |

- **There is speech only while** the VM holds `modem:0` and the output it chose, that output's [protection](#protection) works, and the guest
  has set both call controls (without them its mute button would do nothing). Without `audio:mic` the far end hears silence.
- **Volume:** the guest's 0 to 100 is the nearest of the phone's own steps for that output, 0 the lowest of them, not silence. It acts on all that
  plays on that side during the speech, tones included.
- **From dialing on** the network is heard (announcements, its tones); it hears the microphone once it rings at the other end.
- **It starts** quiet and muted, then takes the guest's values. It ends with the call, the handle, the VM or the service. The phone
  doesn't suspend meanwhile.
- **Every VM's own sound is off the phone's outputs** on a phone with a speech path, from dialing or answering until the call is over, hold
  included; while it only rings, only the calling VM's earpiece is. Android plays its side of a call too, and without a modem of its own that
  is noise at full level. Other outputs (USB, Bluetooth, DisplayPort) aren't touched. On a phone without a speech path only the calling VM is cut.
- **After the call** the sound comes back: 2 s of silence, then a fade-in of 3 s, once the outputs were closed and opened again. `status` says
  `after_call`. A guest that doesn't announce its ringtone's end may be held back for 6 s. The host's own sounds aren't faded.
- **Microphones are silent for every VM** from dialing or answering until the call is over, the VM in the call included; not while it only
  rings. This covers all capture PCMs, also of a VM that starts or gets `audio:mic` meanwhile. They keep running and deliver zeros, so an app
  isn't told: a voice recorder records silence for that time. There is no speech before this is confirmed. The host's own programs aren't cut.
  Afterwards the microphones are back with the user's earlier mute, also when the call's VM ended. `status` says
  `microphones_off`: `wanted`, `done`.
- **Nobody says how the call is** (the modem or its service is gone): no speech, and the guest's sound and all VMs' microphones stay off until the call is known to be
  over, the guest has played nothing for 5 s, or the VM ended. A guest that keeps playing keeps all
  microphones silent until the modem says that there is no call.
- **The path** is the port's, `voice` in `audio.json`: a PCM that holds it open and carries no speech (`pcm`), and the names of its controls:
  `output` (`control`, and its item for `earpiece`, `speaker`, `headset`), `volume` (`control`, and for each of these outputs the
  control's values from the lowest step to the highest), `mic`, `state` (says `Active`). It has to
  go back to silent and muted by itself when the PCM closes. A phone without `voice` has no speech.
- **Test without a guest's controls** (root, gone when the service restarts): `/run/mothership/audio-call-test` with `mic=1 voice=30`. A VM without
  the controls is off the phone's outputs as long as the file is there, in a call or not.

### Tones in a call
What the user must not miss, as short tones of the host on the side the call uses. In order of priority:

| Tone | Sound | At most |
|---|---|---|
| a second call waits | 425 Hz, 2 x 0.15 s | every 10 s, 6 times |
| an alarm rings in any VM | 880 Hz, 2 x 0.12 s | every 4 s until it ends |
| a notification in the call's VM | 660 Hz, 0.12 s | every 10 s; dropped after 20 s |
| after the call: an alarm was missed | 660 Hz, 3 x 0.2 s, loudspeaker | until it was played once, 30 tries; at least 5 s after the call's end, and after the fade-in |

- At least 2 s lie between two tones; a VM that caused 10 in 5 min gets one every 30 s.
- **Level:** Android's for the same sound in a call, on every output: a waiting call -11 dBFS, an alarm -18 dBFS, a notification -20 dBFS, and the call's volume on
  top; the missed alarm after the call -15 dBFS. No tone without a working protection, a known route and volumes of at most 1.0.
- **Alarms that got no tone** are in `/run/mothership/audio-alarms.json` (a restart of the service keeps them, a restart of the phone doesn't) and in
  `status` under `tones.missed`. A guest without `Playback Kinds` that plays something in a call is noted as `unknown`.
- Needs a speech path whose output takes a second stream.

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

**History:** 1.0 (2026.1) initial. 1.1 (2026.1): protection. 1.2 (2026.1): calls. A VM made for 1.0 has sound as before, and no speech in calls.

**Implementation:** the launcher (`audio_slot()` in `crates/mship-launch/src/main.rs`) starts per VM one PipeWire node
per stream, `mship-vm-<vm>.<speaker|earpiece|headset|mic|backmic|headsetmic>` (pw-loopbacks: sinks whose output
`.out`, sources whose input `-in`, mship-audio links; the phone side is passive, so a device only runs while the guest
uses it), and `vhost-device-sound --backend alsa` with `MSHIP_SOUND_STREAMS=out,out,out,in,in,in` and
`MSHIP_SOUND_JACKS=2:hp,5:mic` (mothershipOS's patches, `host/vm-sound/patches`: 0013 streams and jacks; 0011 completion when
played; 0012 device open only while in use; 0015 room in the queues for all streams at once, 0016 playback after an underrun, 0017 streams that don't wait for each other, 0018 jack events without a kick,
0019 playback while the phone's output starts, 0020 a device buffer as large as the guest's,
0021 a stream's commands on their own thread, 0023 the call controls (`MSHIP_SOUND_CONTROLS=1`, into `<vm dir>/audio/controls`), 0024 what plays (into `<vm dir>/audio/sounds`),
0025 a recording's buffers handed over at a pace, which Linux's virtio_snd needs when the guest reads late, 0022 silence in real time, 2 s at most, while the microphone delivers nothing; 0006–0010 PipeWire fixes and
tracing, `MSHIP_SOUND_TRACE=1`). The
backend's PCM `mship_pcm<n>` is the PipeWire plugin with that stream's node (`<vm dir>/audio/.asoundrc`); the jack
state comes from `<vm dir>/audio/jacks` (`hp=0|1 mic=0|1`), which the launcher also serves as the switches device
(crosvm `--input=switches`, `<vm dir>/jack.sock`). `mship-audio` (`crates/mship-devices/src/bin/audio.rs`,
`mship-audio.service`) links the nodes to the phone's devices the VM holds, else to the null sink `mship-silence` (inputs:
the monitor of `mship-no-input`, which nothing plays into); writes the jack state for the headset holder; and makes the host's own routing follow the jack
(card profile: headphones/earpiece, headset mic/built-in mics). Devices: `/etc/mothership/audio.json` (`speaker`,
`earpiece`, `headphones`, each with `node` and `protection`; `mic` (stereo: main, back), `headset_mic`; `host_only`). Control socket `/run/mothership/audio.sock`
(`attach <vm> <handle>`, `detach <vm> [reason] <handle>`, `state <vm> <handle>`, `status`), mothershipd groups `speaker`, `earpiece`,
`headset`, `microphone` (lent while the VM runs). A call's state comes from `mship-modem` on the same socket (`call <vm> <state>`,
`crates/mship-devices/src/call.rs`); the calls are in `bin/audio/call.rs`, the tones in `bin/audio/tones.rs`, the phone's path in `bin/audio/path.rs`. Guest side (PixelOS): the stock AIDL audio HAL with its device list
extended to these devices and PCMs, and Android's wired-accessory handling on input switches
(`pixelOS_16_VM/docs/android-vm.md`). The nio's devices: `devices/nio/docs/audio.md`.
