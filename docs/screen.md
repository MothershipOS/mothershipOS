# The screen: how it works

No compositor. One small program owns the displays and lends each of them, as a DRM lease, to whoever's turn it is: the home
screen or a VM. Who has it draws on it directly, with nothing in between.

```
mothershipd ──front, power──► mship-screen ──lease──► mship-home        the home screen: Skia on the GPU, touch, keyboards
  keys, backlight, rules       (DRM master)  ──lease──► mship-presenter   a VM's pictures, zero copy, real present fences
```

## Who does what

| Job | Who | Where |
|---|---|---|
| Owns the card: modes, leases, black between two borrowers | `mship-screen` (root) | `crates/mship-screen`: `owner.rs` (the rules), `card.rs`, `kms.rs` |
| Whose turn it is, on the panel and on the external display | `mothershipd` | `handover.rs`, `screen.rs` |
| Draws the home screen | `mship-home` (user `mship`) | `crates/mship-home/src/backend/drm.rs` |
| Draws a VM | `mship-presenter`, for both launch paths | `lease.rs`; towards crosvm it is a Wayland server, and only that |
| Panel on and off: the state | `mship-screen`; its `on` is the only truth | mothershipd makes `/run/mothership/screen` and the backlight follow it |
| Panel on and off: the order with the backlight | `mothershipd` | `screen.rs`, `mship_core::backlight` |
| Power key, home key, power menu | `mothershipd`; without it for 8 s `mship-screen`, on/off and home only | `powerkey.rs`, `homekey.rs`, `keys.rs`; `owner_keys.rs` |
| Double tap to wake | the touch driver's own input device says so, mothershipd lights the panel | `mship_core::gesture`, `powerkey.rs` |
| Touch and keyboards, for the host | `mship-home`, while it has the panel and it is lit | `backend/evdev.rs` |
| Touch and keys, for a VM | `mship-inputd`, which grabs them | as its contract says |
| On-screen keyboard, terminal, every page | `mship-home` | `src/ui`, `src/term` |
| Idle timeout | `mship-home` knows the last touch and asks mothershipd for `screen_set`, without mothershipd mship-screen to switch the panel off. The note goes dark after 3 minutes | `backend/idle.rs`; the setting is in `/etc/mothership/power.json` |
| Boot logo to home screen | `mship-system splash-out`, `splash-in` | `ExecStartPre` of `mship-screen`, `ExecStartPost` of `mship-home` |
| Pictures of the screen | `mship screenshot <file>` | `mship-home` draws its scene once more; of a VM there is none |
| The session's environment | `/usr/share/mothership/session.env` | read by `mship-home.service` and by mothershipd for the VMs |

## The socket
`/run/mothership/screen.sock`, one JSON object a line (`proto.rs`), a lease's descriptor in the same packet.
- Only root and the session's user get in. `front` and `power` are root's; the home screen may only switch the panel off. The home screen's name (`.home`) is only for the program
  `mship-home`.
- A lease holds one connector, its CRTC and its primary plane. A borrower can't touch another display with it.
- `mship screen status` and the self check read the same state.

## The rules
- **Taking a display back** is revoking the lease. It works whatever the borrower does; nobody has to agree.
- **Between two borrowers** the pipe stays lit with black. There is no modeset, so the panel doesn't go dark.
- **A borrower dies**: black at once. A VM's presenter has 5 s to come back, then it is home's turn.
  Nobody starts it again, and crosvm connects to it only once: that VM can be shown again once it was restarted.
- **`mship-screen` dies**: the picture stays. systemd keeps the card's descriptor (`FileDescriptorStoreMax`), so the leases live on; who has
  one says so to the new process. What it knew is in `/run/mothership/screen.json`.
- **mothershipd dies**: a VM that is shown stays shown. It takes over what it finds.
- **The home screen shows nothing for 10 s** (40 s the first time after a boot; not while the panel is off): its process is ended and
  systemd starts it again. After the third time in a row, or when none comes for 60 s, the panel says so in plain letters, with the way
  in from a computer, and is lit for it. Off and on with the power key tries again. VMs go on running.
- **Dark is dark.** A borrower is told `on: false` and lights nothing. Who draws on a dark panel breaks this rule, so the home screen reads
  its messages before each picture.
- **No picture of a password**: a screenshot is refused while one can be read.
- All state is in `/run`. An older image finds nothing of it.

## The home screen's pictures
GBM buffers from the GPU's render node, in the best layout the plane also knows (UBWC), passed on without a copy. An atomic flip per
picture, no picture at rest. Context and shaders stay while a VM has the panel. On a machine without a GPU the lease itself serves as the
render node, with llvmpipe (`MSHIP_SOFTWARE_GL=1`).

## Trying it
- On a PC the home screen is a window: `cargo run -p mship-home -- --sim` (feature `window`, in no image).
- The whole thing on a virtual display, in a virtual machine; the PC's own display isn't touched:

      cargo build -p mship-screen --bins --example rig && cargo build -p mship-home
      cargo xtask screen-vm -- sh -c 'MSHIP_SOFTWARE_GL=1 target/debug/examples/rig target/debug/mship-home --sim --panel'

  It kills each program in turn, switches, pulls the second display, and compares what is scanned out (its CRCs). Without the last
  argument it leaves the real home screen out. `docs/dev-workflow.md` says what the machine needs.
- All the programs of a phone together (mothershipd, launcher, presenter, input bridge, home screen; a small client in place of crosvm),
  after `cargo build` of them: `cargo xtask screen-vm --timeout 500 -- target/debug/examples/rig stack target/debug`.
- A test picture on a phone's panel, without a home screen: `RIG_OUTPUT=<connector> rig borrow t 2040ff &`, `rig front <connector> t`.
- Every order of deaths and orders: `cargo test -p mship-screen` (`any_order_of_anything_ends_well`).

## Needs work
- Not finished on a phone yet. Only a phone can answer: the DPU's planes and layouts, the order of the DSI panel's commands at off and on, 60 and
  90 Hz, the touch firmware after a switch-off, suspend, a USB-C display.
- The power key to a picture: about 0.7 s on polaris, 0.65 s of it the panel's own start.
- A VM whose own display was off: the panel goes off and on once (0.7 s) when it is shown.
- A VM whose presenter died can't be shown until the VM is restarted.
- A USB mouse has no pointer on the home screen. A USB keyboard works; its layout is `XKB_DEFAULT_LAYOUT` in `session.env` (US without).
- VMs are always fullscreen; `display_mode: "window"` is ignored.
- Overlay planes aren't lent. No VM used one.
