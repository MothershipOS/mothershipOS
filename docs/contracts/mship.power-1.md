# mship.power 1.x — sleep and clocks

- **Works:** the host side in `mothershipd`: the vote table, CPU/GPU floors, VM freeze (`vm.sleep`/`vm.wake`), display
  power of a VM's own output, phone suspend; the host-built vote for the Ubuntu desktop (display, decoder sessions,
  PSCI SYSTEM_SUSPEND).
- **Not verified:** a VM that decides itself (1.1), on any phone: PixelOS's autosuspend, its alarms, its wakes.
- **Not implemented:**
  - Guest adapters: none (no agent in any VM).
  - Sleep preparation (`prepare_sleep` / `ready` / `not_ready`) for guests that don't suspend themselves.
  - The `codec` floor has no control.

Every participant states what it wants; the host decides. Participants are `mothershipOS` itself and every running
VM. The phone suspends only when all of them agree, and runs its clocks at least at the highest floor anyone asks
for, but never above the caps the host sets (CPU mode, temperature guard, devfreq max).

## Host

`mothershipd` (root, `crates/mothershipd`, power domain in `power.rs`) keeps the table in memory, applies floors,
switches VMs' display outputs, and suspends the phone (suspend-to-idle, after the screen has been off for the sleep
delay) when the table allows it. The `mothershipOS` entry is built there: the phone's screen, the USB dev link, an
external display, charging towards the charge limit, and Settings › sleep. Nothing is written to files: the shell and
tools get the state from mothershipd's API (`/run/mothership/mothershipd.sock`; `power.get`, or `subscribe` to
`power` for a push on every change; `power.set_vote` for host-side agents, root only). Settings › Power votes shows
it raw.

## Entry

| Field | Values | Meaning |
|---|---|---|
| `state` | `active` \| `idle` \| `screen_off` \| `sleeping` \| `suspended` | What the participant is doing |
| `may_sleep` | bool | It agrees to a physical host suspend. Independent of `state` (screen off, but downloading: false) |
| `demand` | `{cpu \| gpu \| codec: low \| balanced \| high}` | Floors while the host is awake. Named levels; the host maps them to the phone's frequencies |
| `reason` | text ≤ 200 | For the UI only |
| `seq` | increasing int | Older requests are rejected |

A participant counts as asleep when `state` is `sleeping`/`suspended`, or it is not `active` and `may_sleep`.
A running VM without a fresh entry (no adapter, disconnected, or no update for 150 s) is `unknown` and **blocks**
sleep.

Floors: the highest level asked for per resource. `cpu` → every policy's `scaling_min_freq`, `gpu` → the GPU
devfreq `min_freq` (`low` = lowest step, `balanced` = a third up the table, `high` = the current cap). `codec` is
recorded but has no control (Venus clocks follow its decode sessions' declared load).

## Guest channel

vsock stream to the host (CID 2, port **7720**). Messages are a 4-byte big-endian length followed by a UTF-8 JSON
object `{"op": …, "id": n, …}` (the `mship.wifi` framing). The host identifies the VM by the peer CID
(`mship_core::vmnet`); a VM's vote is dropped when its last connection closes.

| op (guest → host) | fields | result |
|---|---|---|
| `hello` | `contract: "mship.power"`, `versions: ["1.1", "1.0"]` | `version`, `states`, `levels`, `resources`, `heartbeat_s` (60), `stale_s` (150) |
| `set` | an entry (above) | `status` 0, or −22 invalid, −116 old `seq` |
| `get_state` | — | `sleep_allowed`, `floors` |
| `sleep` | — | the host freezes the VM; the result and then `{"op": "resumed", "reason"}` arrive after the wake |

Every request gets `{"op": "result", "id": n, "status": 0 | -errno}`. The guest sends `set` on every change and
at least every `heartbeat_s`.

## Sleep of a VM that decides itself

Since 1.1. The VM's `vm.json` has the slot `"system_power": {"contract": "mship.power", "version": "1.1", "required": false}` (not the slot `power`, which is
`mship.display-power`). It means: this guest suspends itself as soon as nothing in it needs to run, as on a phone.

1. **The guest decides.** Android suspends when its screen is off and nobody holds a wakelock. Music, a call, a download, navigation or an update
   hold one, so they keep it, and the phone, awake. The host doesn't guess: the VM blocks the phone's sleep until it has suspended itself, however
   dark its screen is.
2. **Its suspend is the platform's:** PSCI `SYSTEM_SUSPEND`. crosvm stops its CPUs and tells mothershipd (`vm.sleep` with `by_guest` and the time of its
   next alarm, [mship.alarm](mship.alarm-1.md)).
3. **The phone suspends** when every VM sleeps and mothershipOS agrees: after the sleep delay the first time, 1 s after a wake that didn't turn the
   screen on.
4. **Something happens:** who sees it asks mothershipd for `vm.wake {"vm", "reason"}`. Only that VM is resumed. The others sleep on.
5. **The guest decides again.** It stays awake 1 s after its resume, so that what waited for it is delivered, and then as long as somebody in it
   holds a wakelock. The host sets no limit.

| `reason` | From | What |
|---|---|---|
| `alarm` | mothershipd | its alarm is due |
| `network` | the service of the network | a packet for it ([mship.wifi](mship.wifi-1.md#asleep)) |
| `call` | the modem's service | a call or an SMS |
| `key`, `touch` | mship-inputd | the power or a volume key, a wake gesture |
| `input` | mothershipd | a USB key, button or mouse taken back from it |
| `shown` | mothershipd | the user opened it |
| `user` | the UI, `mship`, no reason given | asked for |
| `stop` | mothershipd | it is about to be stopped |

A reason mothershipd doesn't know counts as `other`. Per VM it counts sleeps, time asleep, and wakes by reason (`power.get`, `slept`; `mship power`).

**Rules**
- **No wake is lost.** A `vm.wake` for a VM that still runs is remembered for 2 s: if the VM suspends in that time, it runs again at once. A VM woken while the
  phone is on its way down makes the phone wake again within 4 s.
- **A guest that never suspends** keeps the phone awake. Settings › Power votes names it, and `slept` shows it.
- **Several VMs:** the phone wakes for the earliest alarm and resumes the VM it belongs to.
- **Charging** changes nothing for the VM. mothershipOS keeps the phone awake while it charges towards a charge limit, and while its USB dev link is up
  (`stay_awake_usb`).
- **The phone's clock changes:** alarms are intervals and don't move; the guest reads the new time from its clock after its resume.
- **mothershipd restarts** while a VM sleeps: the VM counts as running until it wakes for its alarm or by hand, so the phone stays awake.
- **Older VMs** (no slot, or 1.0): as before, the host builds their vote (below). Alarms need the slot `mship.alarm`.
- **For tests:** `"env": {"MSHIP_VM_STAY_AWAKE": "1"}` in `vm.json` keeps PixelOS from ever suspending. In a build with root,
  `setprop persist.vendor.mship.stay_awake 1` does it in the running VM (0: off again); ours gives adb no root.

## VM sleep

A guest that suspends itself is woken by the host only (virtio devices and the virtual xHCI have no wake
support). A guest adapter may send `sleep` instead and block. The host (or Power & sleep ›
Sleep now, API `vm.sleep`) freezes the VM's vCPUs (`crosvm suspend`), takes its USB devices back
(`mship-usb detach`) and grabs their input devices exclusively. The first key, button or motion, Wake (`vm.wake`),
or stopping the VM (`vm.stop`) hands the devices back and resumes it (`crosvm resume`); the guest's `sleep` then returns
and its normal resume path runs. A frozen VM counts as `suspended` without heartbeats. A guest can hold several
connections (the agent and the sleep helper); its vote is dropped when the last one closes.

## Display power

A VM's own display output (its `mship-presenter` DRM lease, e.g. the USB-C monitor) follows its vote:
off while its `state` is `screen_off`, `sleeping` or `suspended`, on otherwise; VMs without a vote are left alone.
A guest's blanking alone only draws black frames (virtio-gpu has no display power), so `screen_off` must mean
the guest really blanked its screen.

## Adapters

A VM without a guest adapter gets a vote built by the host from what it sees: its display (the presenter reports
`vm.display`: on, or blanked) and its video decoder sessions. A running VM without either is `unknown`.

- **Ubuntu desktop** (no agent in the guest; the host follows it from outside): GNOME blanking closes crosvm's
  window and the presenter reports `vm.display` (→ `screen_off`/`active`); an open session on the Venus decoder
  (virtio-media) counts as `codec: high`; the guest's own suspend (GNOME after 15 min) is PSCI SYSTEM_SUSPEND, which
  mothershipOS's crosvm turns into `vm.sleep` (`host/gpu/patches/crosvm/0004-psci-system-suspend.patch`). The power key is a
  virtio-input KEY_POWER that `crosvm powerbtn` presses (logind powers off, `PowerKeyIgnoreInhibited`).
- **PixelOS:** no guest adapter; it decides itself (1.1, above). While it runs its vote is the host-built one, which never lets the phone sleep.

**History:** 1.0 (2026.1, never registered) votes and floors. 1.1 (2026.1) the slot, VMs that decide themselves, wake reasons and counts, the next alarm.

Standby measurements and the phone side of suspend: the port's notes
([nio standby](https://github.com/MothershipOS/motorola_nio/blob/main/docs/standby.md)).
