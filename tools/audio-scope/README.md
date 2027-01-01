# audio-scope

Shows a phone's audio live in the browser, and logs it: what every output really gets, the microphones, every volume on the
way with the stock system's values marked, the speaker protection's numbers, broken-off streams and the kernel's audio messages.
For bringing up a phone's sound, by a person at the page or an agent on the command line. It needs Linux with PipeWire on
the phone, and nothing in the phone's image.

## Start

```
export MSHIP_PORT=<phone>          # optional: refuse any other phone
./audio-scope start                # puts the program on the phone, opens http://127.0.0.1:8021/
```

`Ctrl+C`, or `./audio-scope end` from anywhere, ends it and takes it off the phone. Without a phone:
`./audio-scope start --simulated` (made up), `./audio-scope start --this-pc` (this PC's own sound).

Two ways to have it:

- **From mothershipOS** (`tools/audio-scope`): `./audio-scope` builds what is missing. It needs Rust, and once
  `rustup target add aarch64-unknown-linux-musl` for the phone's program (`aarch64-unknown-linux-gnu` with
  `aarch64-linux-gnu-gcc` does too). By hand: `cargo build --release --target aarch64-unknown-linux-musl -p scope-phone`.
  With `MSHIP_BUILD_HOST` and `slotctl` it is built on the build machine.
- **As a bundle**: `./audio-scope bundle` makes `out/audio-scope-<version>-linux-<arch>.tar.gz` with the PC program, the phone's
  program, `mship-dev`, the descriptions of the phones in `devices/` and this file. Unpack it anywhere and start; no sources and
  no Rust needed. Only `mship-dev` needs a glibc as new as the one it was built with.

**The way to the phone** is `mship-dev` (the dev link, phone 10.42.0.2). `AUDIO_SCOPE_VIA` replaces it with another command
that can do two things as root: `sh COMMAND SECONDS` (print the output) and `push FILE TO`. The verb takes the place of `{}`:
`AUDIO_SCOPE_VIA="phone-lock {} my-name"` gives `phone-lock push my-name FILE TO`. The PC then connects to 10.42.0.2:8020.

| Variable | What |
|---|---|
| `MSHIP_PORT` | the phone it must be, by its device tree's `compatible`. Not set: the one that is there |
| `AUDIO_SCOPE_VIA` | another way to the phone |
| `AUDIO_SCOPE_PAGE`, `--page` | where the page is, default `127.0.0.1:8021`; for every command |
| `AUDIO_SCOPE_PHONE` | the phone's program's address: 10.42.0.x or this PC, default `10.42.0.2:8020` |
| `AUDIO_SCOPE_PROGRAM` | another build of the phone's program |

## A new phone

1. `./audio-scope start`. A phone without a description shows what can be found by itself: PipeWire's outputs and microphones,
   the sound card's streams and its volumes with the driver's dB scale.
2. `./audio-scope init` writes that as `devices/<phone>/tools/audio-scope.json` (or `phones/<phone>.json` here, which git
   ignores, while the phone has no folder in `devices/`). Move it there: a phone's description lies with the phone.
3. Edit it. Take out volumes nobody needs, give the rest short labels and say which source they belong to (`of`).
4. Find the **stock system's values**: its vendor partition's `mixer_paths*.xml`, its amplifier driver, or a measurement. Set
   `reference` to that system's name and give each mark its value and source. Leave the value out while it isn't known: the page
   then says "unknown". Never guess one; volumes are set by it.
5. Add marks for your own limits, and the kernel messages of your drivers (`kernel`).
6. Add the speaker protection's data, if the driver offers it (below).
7. `./audio-scope check FILE`, then `./audio-scope start`.

## The description

JSON. Only `name` is needed; an unknown key is an error. `phones/simulated.json` uses almost everything.

| Key | What |
|---|---|
| `name` | shown in the page |
| `reference` | the name of the system the reference marks are from |
| `run_as` | the words before a PipeWire command, when it runs for another user: `["runuser", "-u", "<user>", "--", "env", "XDG_RUNTIME_DIR=/run/user/<uid>"]` |
| `sources` | outputs and microphones: `id`, `name`, `kind` (`output`, `mic`), `node` (PipeWire's `node.name`; none: only a group for volumes), `channels` (names), `rate` (48000), `block` (480 frames), `marks` for the node's own volume |
| `card` | the sound card's number, 0 |
| `controls` | volumes of the sound card: `name` (as in `amixer controls`), `label`, `of` (a source's `id`), `unit`, `step` and `add` (shown = number * step + add), `range` (shown, lowest and highest), `card`, `marks`. `choices`: names of the values 0, 1, ...; then the page may set it |
| `pcms` | streams: `path` of the `status` file in `/proc/asound`, `name`, `of` |
| `amplifiers` | the speaker protection, below |
| `kernel` | words in small letters; kernel messages with one of them are shown |
| `clip` | a WAV on the phone for the test sound "clip"; `start --clip FILE` brings one along |
| `simulated` | everything made up |

**A mark:** `{"name": "...", "use": "music", "value": 15, "source": "where this is from"}`. With `reference`'s name it is the
stock system's value, with any other name a limit of your own. No `value`: unknown.

## The speaker protection's data

What is needed is one file, readable by root, that gives a snapshot as text each time it is read from the start, one `name: values`
per line. A debugfs file of the amplifier's driver does it. All lines are optional:

| Line | What |
|---|---|
| `start_ns` | when it was read, CLOCK_MONOTONIC |
| `state` | a word, e.g. `Active` |
| `faults` | faults since the start; a rise is shown as an error |
| `gain_db` | the amplifiers' gains, in a fixed order |
| `chip_millidegrees` | the chip's temperature |
| any other name | samples of a signal, or one plain number |

The same name on several lines is one longer list. `amplifiers` in the description says what the names mean:

- `path`, `hz` (snapshots a second), `hz_max` (the most that can be chosen), `samples`: `hex32` (32 bit with a sign, 80000000 is -1;
  the default) or `number` (decimal, 1 is full scale).
- `speakers`, each with `name`, `of`, and as far as the driver gives them: `current` and `voltage` (names of the lines) with
  `ampere` and `volt` at full scale, `sent` (what goes in, times `sent_factor`), `out` (what the protection passes on), `gain`
  (place in `gain_db`: below `volt_gain_db` the voltage's full scale falls with it), `least_ampere` (below it resistance is noise).
- `values`: plain numbers shown as they are: `name`, `key` (the line), `of`, `unit`, `step`, `add`, `limits`.
- `limits` of a speaker, by graph: where the protection acts, `{"value": 75, "name": "coil limit", "source": "..."}`; `"side": "below"`
  if it acts below the value, `"warm": 75` in place of `value` on `resistance`: the coil that much warmer.

| The driver gives | The page shows |
|---|---|
| nothing | sound, volumes, streams, kernel messages; no protection graphs |
| `state`, `faults` | whether it protects, and every fault |
| current and voltage | also the coil's resistance and its warming (an estimate: copper, against the first measurement) |
| `sent` and `out` | also how much the limiter takes away |
| finished numbers (temperature, excursion) | those, through `values` |

**The bus:** a snapshot usually goes over the same I2C bus as the amplifier's control. Reading too often can make the driver
time out, and a careful driver then switches the outputs off. Read in blocks in the driver, start with `hz` 2, raise it only while a
long test with music shows no error, and set `hz_max` to what was proven. After an error the tool waits 10 s and goes on at
half the rate.

## Commands for agents

They ask the running one, print JSON, and fail with an exit code.

```
./audio-scope status                              # connected, levels, values, states, the last events
./audio-scope snapshot --last 10 --png /tmp/a.png # the last 10 s as numbers, and as a picture
./audio-scope wait 'faults > 0' --seconds 60      # any name in status.now
./audio-scope run steps.json                      # play a sequence, measure each step
./audio-scope do '{"do": "volume", "source": "speaker", "value": 0.5}'
./audio-scope do '{"do": "play", "source": "speaker", "sound": "pink", "db": -30, "seconds": 5}'   # tone, sweep, pink, clip
./audio-scope stop                                # silence everything; unmute ends that
./audio-scope mark 'new tuning'; ./audio-scope log on; ./audio-scope replay FOLDER
```

A step for `run`: `{"name": "quiet tone", "play": {"source": "speaker", "sound": "tone", "hz": 1000, "db": -30, "seconds": 2}, "from": 0.5, "to": 1.9}`.
It ends after the first error unless the step has `"go_on": true`.

## What it doesn't do

- **It only reads,** apart from: an output's PipeWire volume (0 to 1), mute, the test sounds, and controls with `choices`. It has no
  switch for the speaker protection and doesn't change the amplifiers' gains.
- **Microphones are private.** They are off until switched on. A log holds only their levels and coarse spectra; sound itself is
  written only while "Record sound" is on. The last 10 minutes are kept in memory.
- **Its own sound ends** with STOP, and within 1.5 s when the PC is lost.
- **Only this PC** reaches the page. The phone's program listens on the dev link and takes one PC at a time.
- **Logs** are in `~/.local/share/audio-scope`, never in a repository.
- What the sound card adds after PipeWire is only visible where the protection's data shows it.
