# mothershipOS home: design

The touch UI in liquid glass: a home screen with one large pill per VM, and everything else the phone is set up with: the VMs' pages,
the phone's settings, the store, hardware, a terminal, a keyboard on the screen. Everything a frame shows is drawn by the GPU. Who owns
the display is in [docs/screen.md](docs/screen.md).

## Parts
| Crate | What | Knows |
|---|---|---|
| `mship-liquid` | theme, scene, fonts, springs, the renderer, pictures without a window | Skia on GLES; no window system, no mothershipd |
| `mship-home` | model, mothershipd or a simulation, input, screens, terminal, backends | scene and theme; only `backend/` knows DRM, evdev and, for a window, Wayland |

```
mothershipd / sim --Incoming--> ui::App --Scene--> render::Renderer --> bound framebuffer
backend --Input, time, size--> ui::App --Wish--> backend
theme.toml --reload--> App and Renderer
```
- Lengths are dp: the screen is `layout.width_dp` (393) wide.
- `ui` is pure: no clock, no GL, no window system. Time comes in, a scene goes out, so tests and recordings are exact.
- Time only moves forward in seconds; springs are exact for any step.
- A backend draws when `Next` says so, or when the renderer says text still flows. `Idle` = no frame at all.

## GPU
Skia draws everything, on the GPU only (`skia-safe` 0.159.0, MIT; Skia itself BSD-3). Shapes, pictures, layers, blur and shadows are
Skia's; the glass and the liquid text are our own shaders in it (SkSL runtime effects, `Mesh`). Without a GPU context there is an
error, never a picture drawn by the CPU.

Ganesh on GLES: freedreno's GLES is what both phones already run, one EGL context serves a GBM surface and a window, and Ganesh
is what has run on Adreno for years. Ganesh on Vulkan and Graphite would bring a second driver (turnip) and, with Graphite, a young
backend, for gains (many draws, many threads) that a frame with a handful of draws doesn't have.

The CPU does layout, input and state. Icons are uploaded once. Motion is uniforms: the drops of a changing text get their start and
end once, the vertex shader moves them.

| Pass | Target | When |
|---|---|---|
| background | full size | once per size and theme |
| blur (of the background, of a page) | 1/4, 1/8, 1/16 of the screen, by halves | with the picture it is made from; a frame later when a sheet begins to come |
| text field (drops added up) | half float, one atlas for all lines that need it | only lines that are new, changed or flow |
| text light | 1/4 of the atlas | the same |
| text (edge, glow, slope) | 8 bits; all lines that are new in a frame share one, flowing ones another | the same |
| page (what lies below a sheet, or rests below something that moves) | full size | once, and when something on it changes |
| rest (what rests on the topmost page while a few things on it change) | full size | once, and when other things begin to change |
| screen: background, glass, text, pictures, graphs | full size, one pass | every frame that is due |

One full-size pass a frame, no reading back of it and no `saveLayer`: what a tile GPU (Adreno 630/650) is good at. Opacity and the
soft edge of a clip are in each item's own shader. Glass samples the blur steps, so blur costs a few texture lookups per pixel. A
scene at rest is the screen pass alone, and no frame at all when nothing asks for one.

What rests is drawn once: everything before an `Item::Backdrop` (a sheet over it) or an `Item::Still` (something small that moves all
the time) becomes a picture that is kept until an item on it changes. So a sheet on its way costs less than the home screen does.

The half floats are RGBA16F: Ganesh doesn't draw into RG16F on GLES. Drops are added up with plain `SrcOver` and an alpha of 0,
because `Plus` on a float target makes Ganesh read the target. Without half floats it is 8 bits and less smooth; which formats were
taken is in the log and in the bench. Software GL is refused (`MSHIP_SOFTWARE_GL=1` allows it, for tests).

Every shader is made before the first frame is shown (`Renderer::warm_up`; a test checks that none is made later). Skia has no cache
on disk for them here, Mesa has its own (`MESA_SHADER_CACHE_DIR`).

The topmost page needs no `Still` for a few things that change on it (numbers, a pill that fills up): when the same items move in two
frames in a row, what neither moves nor lies over them becomes a picture by itself (`render/top.rs`), and a frame is that picture and
the rest. All text that flows is one draw a size, its drops go to the GPU once a change.

With `MSHIP_LOG=debug` the renderer logs once a second how many pictures it drew, their CPU time and what the slowest one did;
`MSHIP_GPU_TIME=1` adds their GPU time. `Renderer::time_passes` times single passes, but waits for the GPU: for the bench only.

Budget on the phone: 60 Hz on polaris, 90 Hz on the nio. `mship-liquid-bench` prints GPU and CPU time of each kind of frame and of each
pass; PC numbers say nothing about the phone. polaris (Adreno 630): 3 pills at rest 4 ms GPU and 4 ms CPU, 8 pills 6 and 6.

**Glass** has thickness: a signed distance to the union of up to 8 rounded rectangles (smooth minimum: they flow together like
drops) gives a height with a curved bevel, that gives a normal, and the normal bends what is behind (by thickness), splits colours
at the edge and catches the light. The light is the theme's `[light]`, moved by `Scene::tilt` (a hook for the phone's tilt). Glass on
glass doesn't see the pixels below it: it takes that glass's colour, its liquid's and its blur as uniforms.

**Liquid text**: a terminal bitmap font, each pixel a drop. A drop is a B-spline, and those of neighbours add up to exactly one: a
straight stroke has a straight edge, corners are round, holes in letters stay open. Smaller drops join pixels that touch only at a
corner. The surface is a level of the sum; the field also gives the slope (highlights) and the light around. A changed text sends its
drops to the new letters; those too many or too few sink or rise, as a whole stroke. A new text is simply there.

**A terminal** (`Item::Grid`) is the same font as it is, pixel by pixel, in one draw: nothing flows or glows.

**Graphs** (`Item::Graph`) glide without a new scene: who measures writes into a `Series` from its own thread, the renderer reads it. A
new value makes its row of texels again (a few kB), between two values only a uniform changes. `Renderer::draw` asks for another frame
as long as something measured is in view. Below a sheet a graph is part of the picture and stands still.

## Keys
- Every key press, from a real keyboard or ours on the screen, is `Input::Stroke(Stroke { typed, mods })`: `Stroke::text("c", mods)` or
  `Stroke::key(Key::Up, mods)`. The text is the letter itself, never a control character: Ctrl is in `mods`.
- Escape is `Key::Escape`; the phone's way back is `Key::Back`. Only the terminal tells them apart, everywhere else both go back.
- `backend/keys.rs` turns keysyms into strokes and knows neither Wayland nor evdev: `translate(keysym, text, mods)`.
- A page asks for the keyboard with `Wish::Keyboard(Some(kind))` and lets go of it with `None`; `keyboard::Kind` is `Text`, `Password`, `Number`,
  `Url` or `Terminal`.

## Pages and sheets
- `ui/page.rs`: trait `Page`. A page draws itself from the model into an `Out` (items and what can be touched), answers taps (`act`), sliders
  (`slide`) and keys (`typed`), and asks for things through `Fx`: `ask` a request whose answer comes to `answer`, `sheet` a question or a
  form, `go` to a `Place`, `wish`, `say`. It is told when it is `closed`.
- `ui/place.rs` has the names of all full pages, `ui/pages/` one file each. A full page lies on a stack over the home screen; its title
  stands beside the way back.
- `ui/sheet.rs`: the one bottom sheet, for a VM's page, adding, the power menu and every question. It comes from below as one piece with
  its content complete, hangs on the finger, and turns into the next content instead of closing for it.
- `ui/cards.rs`: what pages are made of (cards, rows, switches, sliders, choices, tiles, paragraphs). Texts to read are calm; titles,
  values and what is changing are liquid.
- Nothing that can't be undone happens without a question. What mothershipd refuses is said where it was asked, and the old value is back.
- Every page works without mothershipd, without the hardware (`device.json` has none) and with a phone full of it: the simulation has a
  scene for each (`--sim=<scene>`), and `shots()` of a page names the pictures `examples/shot.rs` takes of it.

## Measured values and curves
| What | Where it comes from | How often |
|---|---|---|
| CPU | `/proc/uptime` (idle time of all cores, less what waited for the disk); of a VM `cpu.stat` of its cgroup | `[graph] hz`, 30 a second |
| memory | `/proc/meminfo` | 30 a second |
| GPU, the phone's and each VM's | fdinfo of its clients, which only root can read: mothershipd counts, topic `meter` | 30 a second; fewer if that costs more than 3 % of a core |
| power, network, storage, each core, clocks | `/sys`, `/proc` | 4 a second |
| temperatures, processes | `/sys`, `/proc` | every 2 s |

- `gauge.rs` measures in two threads of its own, one for what is fast. They live as long as the page is drawn, and the fast one sleeps
  unless a curve is in sight: not below a sheet, not scrolled away, not with the panel off. mothershipd's thread sleeps until somebody
  subscribes to `meter`.
- mothershipd writes counters into `/run/mothership/meter` (`mship_core::meter`), mapped by who reads them: no message per value. An older
  mothershipd is asked for `resources` every 2 s. A card says so when a value comes less often than promised.
- Values go into a `Series` (`mship-liquid`): a ring of time slots without a lock. A slot in which nothing was measured is a hole, and
  nothing is made up but the line over up to three missed ones. Measuring fast doesn't allocate (`tests/gauge.rs` counts).
- `Item::Graph` is drawn from the series: the renderer moves the curve on by the time alone, three slots behind, at the panel's rate.
  The event loop draws the same scene again for it (`Pace::glides`) and asks the UI only when something came or its own time is due:
  four times a second for the numbers.
- What changes all the time goes to `Out::moving`, which is drawn after `Item::Still`; the rest of the page stays one picture. The ids
  of such texts contain their value: they are there at once and don't flow.
- What it costs is in the log: of measuring when the curves go out of sight (`graphs: …` of mship-home, `meter: …` of mothershipd), of
  questions and pictures with `MSHIP_LOG=debug`. Not measured on a phone yet.

## Keyboard and terminal
- `ui/keyboard.rs`: our own keyboard on the screen, English and German, one layout for each `Kind`. It lifts what is typed in on one curve.
  Nothing typed is kept; while a password can be read, no screenshot is given out.
- `term/`: `alacritty_terminal` (Apache-2.0) on a pty of our own, read in the event loop. One shell, which goes on when its page is left.

## Renaming
The user's name is a setting of the VM, in `/var/lib/mothership/config/vm-names.json` (not in its settings file, which an older
mothershipd writes anew with the memory limit alone; a `name` there counts while there is no entry): outside the
VM's folder, which belongs to its package, and gone with the VM. `vm.rename {vm, name}`; an empty name goes back to the package's.
Id and folder never change.
