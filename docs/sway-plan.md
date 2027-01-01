# The screen without sway: a plan

`mship-home` runs under sway like the GTK shell did. This is what sway does today, what would do it on DRM/KMS directly, in which
order, and how to go back. Nothing of it is built except what "Where it stands" says.

## Why
One program between the GPU and the panel less: no second composition, one frame less until the picture is seen, a boot into the
home screen without an empty compositor in between, and two patched projects less to keep (`host/sway`: sway and wlroots).

What it can't be for: the VMs. They draw on the panel themselves through their lease already (`mship-presenter`), sway is not in
their way.

## What sway does today

| # | Job | Where | Who takes it over |
|---|---|---|---|
| 1 | Owns the panel: mode, CRTC, page flips, DRM master (through seatd) | `mship-sway.service`, `sway.conf`, `mship-system session-setup` (card, connector, scale, disabled connectors) | `mship-home`, `backend/drm.rs`: GBM surface, atomic flips, libseat for the card |
| 2 | Lends the panel to a VM: `lease_output <panel> on/off`, `wp_drm_lease_device_v1` | `handover.rs` `show_vm`/`show_host`; `mship-presenter/src/lease.rs`; both patches in `host/sway` | `mship-home`: `drmModeCreateLease` / `RevokeLease`; the lease's fd over a Unix socket to the presenter |
| 3 | Lends the external display the same way, at the same time | `handover.rs` `display-ext`; `mship-launch/src/linux.rs` (offers again when no lease was taken); wlroots patch: a leased CRTC stays taken | the same code, the second connector with a CRTC and a plane of its own |
| 4 | Tells whether the panel is back after a lease | `session::outputs()` in `show_host`, `show_vm` | an answer of the screen socket, no polling |
| 5 | Shows VMs as windows (`display_mode: "window"`): workspaces 2 and 3, fullscreen, scale 1 | `vms.rs` `show`, `handover.rs`, `for_window [title="^crosvm$"]` | nobody: these VMs move to the lease first. Without a `display_mode` a VM has the lease already |
| 6 | Panel off and on (DPMS), and says which (`output_power`) | `mothershipd/src/screen.rs`; the order with the backlight in `mship_core::backlight` | `mship-home`: CRTC `ACTIVE`; the order stays mothershipd's |
| 7 | Touch off and on (`input <id> events`) | `screen.rs` | `mship-home` closes or opens the evdev node |
| 8 | Touch for the host's programs, mapped to the panel | sway's libinput, `device.conf` | `mship-home` reads evdev (multitouch type B). While a VM has the display `mship-inputd` grabs the node, as today |
| 9 | Idle timeout | `exec mship idle`: `swayidle` (`ext_idle_notify_v1`); `handover.rs` `idle()` kills and starts it | `mship-home`: it knows the last touch; `mship screen off` stays the way to switch off |
| 10 | The way home: back to workspace 1 | `homekey.rs`, `powerkey.rs` (power menu), `show_host`, `only.rs`/`terminal.rs` | nothing left to switch: one program, its own pages. The keys themselves are read by mothershipd, not by sway |
| 11 | Hands over from the boot logo | `splash.rs`: dark before sway, `splash-in` waits for the home screen's window in sway's tree | `sd_notify(READY=1)` after the first page flip; the two fades stay |
| 12 | Terminal (`foot`), a workspace of its own, a gap under the cutout | `terminal.rs`, `sway.conf`, `session.rs` | a terminal page in `mship-home` |
| 13 | On-screen keyboard: `wvkbd`, layer shell, virtual keyboard, the windows shrink | `sway.conf`, `terminal.rs`, `main.rs`, `mship-home/src/backend/outside.rs` | a keyboard drawn by `mship-home` |
| 14 | The GTK shell's pages over the home screen, workspace `page` | `only.rs`, `sway.conf` | each page rebuilt in `mship-home`: phone settings, store, a VM's hardware |
| 15 | The scale of the interface | `settings.rs` (`output … scale`), `handover.rs` `session_scale` | the theme's `layout.width_dp` |
| 16 | Is the session, for programs started as its user: environment, sockets | `mothershipd/src/session.rs` finds sway's process and takes its environment | written down by the unit, not read from a process |
| 17 | The parent of VMs started from the screen, sound's environment | `mship-sway.service` (`OOMPolicy=continue`), `audio.conf` | the new unit, the same lines |
| 18 | Screenshots (`grim`, `wlr-screencopy`) | in the images, no source calls it | `mship-home` reads its own picture back, on request |
| 19 | Keys: none. sway must not bind any | `sway.conf`, `mship-inputd` | nothing to do |

What names sway without needing it, and changes with it: `mship-check` (`display.session*`, `phone.idle`, `phone.keyboard`, `phone.terminal`,
`src/session.rs`, the guard's sway parser), `yocto` (`screen.py` runs the images' sway on `sway.conf`; recipes `sway`, `wlroots`, `wvkbd`; the
packages of `mothershipos`), the handle tests (`display.rs`, `display/eye.rs`: who made the framebuffer on the panel, by the process' name
`sway-mship`; `display_power.rs`), `mship-gpu-noevict.service`, `docs/ports.md`, `docs/dev-workflow.md`, `host/README.md`.

## The order
Each step is useful alone, runs on both phones before the next, and leaves sway working until step 6.

1. **`mship-home` as the shell, under sway.** The switch in `sway.conf`. Measure frame times and idle on both phones. Everything below
   waits for this to be good.
2. **No more programs beside it** (jobs 12, 13, 14, 15): keyboard first (every text field needs it), then the pages, the terminal last
   (a VT parser; `foot` can't come along). This is most of the work, and worth it even if sway stays.
3. **No more windows** (5): every VM on the lease; `display_mode: "window"` refused with a sentence, `vms.rs` loses its workspaces.
4. **One place that talks to the screen** (1, 2, 3, 4, 6, 7, 10, 16): mothershipd calls `session::sway()` at some twenty places. Put a small
   trait before them (`power`, `touch`, `lend`, `take`, `front`, `lent`), sway behind it, nothing else changed. The presenter gets its lease fd
   from a trait too. The handle tests keep passing: that is the proof.
5. **`backend/drm.rs`** behind the feature `drm`, with a screen socket (`/run/mothership/screen.sock`, root and group mship, `SCM_RIGHTS` for
   leases) as the trait's second implementation; `mship-screen.service` with `Conflicts=mship-sway.service`. Both in the images, sway the default.
   Order inside: panel and flips, touch, power, panel lease, external display, idle timeout, boot handover.
6. **The default changes** after two weeks on both phones with the handle tests `display`, `display-ext`, `display-power`, `touch` green. One release
   later sway, wlroots, `wvkbd`, `swayidle`, `foot`, GTK, the two patches and their checks go.

## Better
- A frame less of delay (sway composes at the next refresh after ours), no copy: our buffer is the panel's.
- Memory: sway, GTK, `wvkbd`, `swayidle` and `foot` are gone. How much is to be measured, not guessed.
- The handover is one atomic commit's business instead of a command, a Wayland event, a request and a poll of 100 ms steps.
- Images without GTK and libadwaita build faster; no patches to carry to new sway releases.

## Worse
- A crash of `mship-home` is the screen's crash: it holds DRM master and the leases, so a VM's picture goes with it. Today sway survives the
  shell. Answer: the KMS and lease part in a small process of its own, if the crashes of step 1 and 2 say it is needed.
- No foreign window ever again: no `foot`, no GTK tool, no quick test program on the panel.
- What wlroots knows about hardware becomes ours: modifiers, plane choice, hotplug, DisplayPort training failures, colour formats.
- A bug in it is found on a phone, not on a PC: a desktop's compositor owns the PC's display.

## What can go wrong
| What | Why we know | What helps |
|---|---|---|
| `EBUSY` at a lease or modeset | a lessee that left its pipe lit keeps the CRTC (`kms.rs` `close`); wlroots gave a lent CRTC away (our patch) | never touch a lent CRTC; after a lease ends switch the pipe off once, then a modeset |
| A dark panel behind a lit backlight | `show_vm`'s comment; `backlight::panel_on` waits for the first frame | the trait answers only after the flip |
| The card isn't ours yet at boot | `session.rs` waits for udev's record: else sway ran without a GPU | keep that wait |
| A phone that no longer sleeps | a flip loop or a timer that stays on | the backend draws on demand only, `MSHIP_LOG=debug` counts; the sleep test before and after |
| Touch reaches both the VM and the home screen | today sway's `events disabled` and the grab each hide the other's mistakes | the node is closed before the lease is given |
| No way to see what is wrong | no second program on the panel | telnet and ssh stay; mothershipd switches back (below) |

## Going back
- Until step 6 both units are in the images. Off: `systemctl disable mship-screen && systemctl enable mship-sway`, then a restart of the phone.
- By itself: three failed starts of `mship-screen.service` within a minute start `mship-sway.service` (`OnFailure=`, `StartLimitBurst=3`).
- Before that, step 1's switch: the two `exec` lines in `sway.conf`.
- The read-only images of the last release stay the last resort (`docs/dev-workflow.md`).

## Where it stands
- Step 1 is built and runs on a PC; not on a phone yet. A crash: `mship-home.service` starts it again, a GPU reset: it begins anew
  itself. For it the home key goes back from the workspace `page` as from `terminal`
  (`homekey.rs`), and the fade-in after the boot logo waits for either home screen's window by its exact name (`splash.rs`). With `mship-shell`
  as the shell nothing changes.
- A prototype of step 5's first part, `crates/mship-home/src/backend/drm.rs`: picture and touch, `cargo build -p mship-home --features drm`,
  `mship-home --drm`. In no image. Tested: pictures drawn into GBM buffers on a PC's render node, and the touchscreen's events from a list.
  Never tested: a modeset, a page flip, a real touchscreen, any phone. It uses the old mode-setting calls; leases and screen off need atomic ones.
