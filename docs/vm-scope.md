# VMs that outlive mothershipd (design)

**Not implemented.** Today a VM ends with `mothershipd`: launcher, crosvm and helpers run in cgroups below
`mothershipd.service`, and systemd stops everything in a service's cgroup with it. A crash or an update of the daemon
(`Restart=always`, 3 s) cuts every running VM's power, whatever the guest had not written is lost, and the phone's screen
returns to the host.

## Goal
- A crash, restart or update of `mothershipd` leaves running VMs running, the shown one on the panel.
- The restarted daemon knows them again: who holds what, who sleeps, whose screen is off, their CPU share and memory.
- Stopping a VM, powering off and a crashing launcher work as now.

Not a goal: VMs outliving their launcher or an update of crosvm.

## Proposal
Each VM gets a transient systemd scope of its own, `mship-vm-<name>.scope` in `mship-vms.slice`, made by mothershipd when it
starts the VM (systemd's `StartTransientUnit`, with the launcher's pid). Launcher, crosvm and helpers are in it, as they are in
`vm-<name>` now.
- **Lifetime inside is unchanged**: crosvm and the helpers end with the launcher (parent-death signal). Nothing in the scope
  depends on mothershipd being its parent; without one, init reaps the launcher.
- **Pool**: the scope is delegated (`Delegate=cpu memory`), so `pool.rs` sets `cpu.weight` and `memory.oom.group` as now, at
  another path. `mship-vms.slice` needs the weight `mothershipd.service` has: weights only compare siblings.
- A scope rather than a service `mship-vm@.service`: the daemon keeps the start (session user, its environment, log, network
  cards first) as it is. A service would have to do that without the daemon.

## Reattaching
At its start mothershipd looks for running VMs (`vm::running_dirs`, which reads the processes, not its own memory) before it
answers anyone, and takes each over:

| What | Today, after a restart | Needed |
|---|---|---|
| Who holds which group | kept (`/run/mothership/handover.recover`) for VMs that run | nothing new |
| Display lease | held by the VM's presenter from `mship-screen`; the daemon isn't part of it | don't light or lease the panel again while a VM has it (`show_vm` has this check) |
| Device services | keep what they lent, tell the daemon through their handle files | on a first look, take every service as known, not as restarted: else all groups are attached again |
| `crosvm.sock`, `input.ctl`, `jack.sock`, `slot-*.sock` | made by crosvm, helpers or launcher; the daemon connects per request | nothing new |
| Guest power channel (vsock 7720) | dropped; the guest's adapter has to connect again | until it does, no vote: keep the last one instead of "active" |
| Asleep (`frozen`) | only in memory | **write it down**, and answer the guest's pending suspend call: see below |
| Screen off (`display_off`, `screens`) | only in memory | write it down, or ask the presenter (`display.state`) |
| Network cards | kept in `/run/mothership/vmnet/`; removed for VMs that don't run | nothing new |
| `busy`, `last_stop` | only in memory | a stop cut off by the crash is taken up again; `last_stop` may be lost |
| Launcher's calls to the daemon | fail while it is away | repeat `HandoverGive` and `HandoverRelease` until answered |

One file per VM, `/run/mothership/vm/<name>.json` (asleep and since when, screen off, last vote, stopping), written when it
changes and removed with the VM. In `/run`: a reboot ends every VM anyway. A file whose VM doesn't run is ignored.

## What can go wrong
1. **A sleeping VM nobody wakes.** crosvm is suspended and the new daemon doesn't know: the VM is dead to its user, alarms and
   messages included. The file has to be written before crosvm is suspended; if in doubt, wake it. The guest's own suspend
   call waits on the lost connection, so its adapter must take a lost connection as "resumed".
2. **Power off without a clean shutdown.** mothershipd's own power off stops the VMs first (`stop_all`). Any other
   (`systemctl poweroff`, a critical battery handled elsewhere) has systemd end the scopes itself, with SIGTERM to all of a scope's
   processes at once: crosvm dies before its guest has written. The daemon needs an `ExecStop` that stops the VMs when the
   system goes down (not when only the daemon does), the scopes have to be ordered to stop after it, and its stop timeout has
   to be longer than a guest's shutdown.
3. **Old programs after an update.** The new daemon talks to launchers, presenters and helpers of the version before. Their small
   protocols (`input.ctl`, signals to the presenter, the launcher's API calls) become an interface between versions: the VM's
   file names the version it was started with, and a VM of an incompatible one is shown as "restart needed", not driven wrongly.
   crosvm itself is only new after the VM's restart.
4. **Two owners for a moment.** A launcher that ends while the daemon is away releases nothing. The handover's `recover` drops
   holders that don't run, but the device services must hear it too: detach them at the reattach.
5. **A daemon that crashes because of a VM** meets the same VM after each restart. After 3 crashes within a minute it should start
   without taking the VMs over, offering only to stop them.
6. **The screen belongs to a VM while the daemon is away.** Nobody handles the assist key or the power key for those seconds, and the
   panel can't be taken back. If the daemon doesn't return, the phone looks hung: the unit's start limit must end in stopping
   `mship-vms.slice`, which revokes the lease.
7. **"Stop mothershipd" no longer means "no VMs".** Whatever relies on it has to stop the slice instead: updates of the images, the
   handle tests, the factory reset.

## Steps, each useful alone
1. State per VM in `/run/mothership/vm/`, read at start. Nothing changes yet, as VMs still end with the daemon.
2. Launcher: calls to the daemon are repeated. Guest adapters: a lost power channel means "resumed", then connect again.
3. Scopes and slice, behind a setting; the ordered shutdown (2 above) with it, not after it.
4. The setting on by default once the tests below pass on nio and polaris; then the setting goes.

## Tests
- `display: mothershipd restarted while a VM is shown` expects the opposite of today: the same crosvm pid, the picture still on the
  panel, `mship` naming the VM as holder, and the panel back with the host when it is taken.
- Killed (`SIGKILL`) and restarted with a VM asleep: it wakes by key, alarm and message. With one starting; with one stopping.
- The launcher killed while the daemon is away: no group stays with the VM.
- `systemctl poweroff` with a VM running: the guest's file system is clean at its next start.

## Open question
Is an update of the images allowed to leave VMs running? They are on the old crosvm and launcher until they restart, but
nothing is interrupted. The alternative, stopping them for an update only, avoids most of 3.
