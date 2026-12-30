# mship.display 1.x

- **Works:** a DRM lease of the panel (PixelOS) or the USB-C external display (Ubuntu desktop) with the guest's
  buffers scanned out zero-copy.
- **Not verified:** pacing at the nominal rate while empty, and attached for frames crosvm copies through shared memory
  (dumb buffers, blobs in guest memory), with a guest kernel that fences its flushes.
- **Needs work:**
  - No pacing for the installed Ubuntu VM: its kernel doesn't fence its flushes, so its page flips complete at once,
    also while empty. `linux/patches/0002-virtio-gpu-fence-every-primary-flush.patch` (Ubuntu VM repository) does; it
    comes with the VM's next package.
  - Frames still drop in PixelOS 17: with the blurred notification shade about 12% of frames take two vblanks at
    90 Hz (perfetto frame timeline, 2026-11-23: SurfaceFlinger GPU deadline missed, Display HAL), after the
    nonblocking present (pixelOS_17_VM goldfish patch 0003) took it from ~48%.
  - `efi-virt-arm64` gets the external display (`display:dp0`, group `display-ext`) hot-plugged at the monitor's
    preferred mode: the display appears and disappears with the monitor, which 1.0 (a fixed mode for the VM's
    lifetime) doesn't describe.

**Guest view:** one virtio-gpu device with one scanout (display 0).
- The scanout mode is the panel's: width × height px, refresh rate, DPI (`caps`). It never changes while the VM
  runs.
- The guest may present any buffer the virtio-gpu device lets it create. The host may scan buffers out directly
  (zero copy) or copy them; the guest can't tell the difference. mship-presenter scans out directly, and copies for a
  while (10 s, longer each time it recurs, at most 10 min) when the guest draws into the buffer on screen 3 times
  within a second.
- Frame pacing: a flush (and the Wayland frame callback behind it in crosvm's display path) completes no faster
  than the panel refresh rate, whether or not the slot is attached. It is the flush's fence that waits: a guest
  that flushes without a fence (a stock Linux virtio-gpu driver, for all but dumb and imported guest blobs) isn't
  paced by the host.

**Caps:** `width`, `height`, `refresh_hz`, `dpi`. nio: 1080 × 2520, 90 Hz, 420 dpi.

**Attached:** the guest's newest frame is on the panel within one refresh (panel stays off if the guest's last
`mship.display-power` state is OFF).
**Release:** immediate; the panel goes back to the host. The guest isn't told.
**Empty:** frames are accepted and dropped, pacing continues at the nominal rate.

**History:** 1.0 (2026.1) initial.
