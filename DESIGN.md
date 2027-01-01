# mothershipOS home: design

The touch UI in liquid glass: a home screen with one large pill per VM, and the VMs' pages. Everything a frame shows is drawn
by the GPU. The rest of the shell (settings, store, terminal, a VM's hardware) stays in the GTK shell for now and opens from
here.

## Parts
| Crate | What | Knows |
|---|---|---|
| `mship-liquid` | theme, scene, fonts, springs, the renderer, pictures without a window | Skia on GLES; no window system, no mothershipd |
| `mship-home` | model, mothershipd or a simulation, input, screens, backends | scene and theme; only `backend/` knows Wayland |

```
mothershipd / sim --Incoming--> ui::App --Scene--> render::Renderer --> bound framebuffer
backend --Input, time, size--> ui::App --Wish--> backend (keyboard, a GTK page)
theme.toml --reload--> App and Renderer
```
- Lengths are dp: the screen is `layout.width_dp` (393) wide. Nothing depends on sway's scale.
- `ui` is pure: no clock, no GL, no Wayland. Time comes in, a scene goes out, so tests and recordings are exact.
- Time only moves forward in seconds; springs are exact for any step.
- A backend draws when `Next` says so, or when the renderer says text still flows. `Idle` = no frame at all.

## GPU
Skia draws everything, on the GPU only (`skia-safe` 0.159.0, MIT; Skia itself BSD-3). Shapes, pictures, layers, blur and shadows are
Skia's; the glass and the liquid text are our own shaders in it (SkSL runtime effects, `Mesh`). Without a GPU context there is an
error, never a picture drawn by the CPU.

Ganesh on GLES: freedreno's GLES is what both phones already run, one EGL context serves a Wayland surface and a GBM one, and Ganesh
is what has run on Adreno for years. Ganesh on Vulkan and Graphite would bring a second driver (turnip) and, with Graphite, a young
backend, for gains (many draws, many threads) that a frame with a handful of draws doesn't have.

The CPU does layout, input and state. Glyph bitmaps and icons are uploaded once. Motion is uniforms: the drops of a changing text
get their start and end once, the vertex shader moves them.

| Pass | Target | When |
|---|---|---|
| background and its blur steps | 1/2 .. 1/16 of the screen | once per size and theme |
| text fields (drops added up, half float) | small surfaces, one a line or an atlas | only lines that changed or flow |
| backdrop of a sheet and its blur steps | 1/2 .. 1/16 | when a sheet opens or the page below changes |
| the screen: background, glass, text, pictures | full size, one pass | every frame that is due |

One full-size pass, no reading back of it (no `saveLayer` with a backdrop filter over the whole screen): what a tile GPU (Adreno
630/650) is good at. Glass samples the blur steps, so blur costs a few texture lookups per pixel. Budget on the phone: 8 ms for
polaris (60 Hz), 6 ms for the nio (90 Hz). It has to be measured there (`mship-liquid-bench`); PC numbers say nothing about it.
Every shader is compiled before the first frame is shown (a warm-up, and a cache on disk), so no animation waits for one.

**Glass** has thickness: a signed distance to the union of up to 8 rounded rectangles (smooth minimum: they flow together like
drops) gives a height with a curved bevel, that gives a normal, and the normal bends what is behind (by thickness), splits colours
at the edge and catches the light. The light is the theme's `[light]`, moved by `Scene::tilt` (a hook for the phone's tilt).

**Liquid text**: a terminal bitmap font, each pixel a drop. The drops' fields add up, the surface is a level of the sum:
neighbours flow together smoothly, holes in letters stay open. The field also gives the normal (highlights) and the light around.
A changed text sends its drops to the new letters.

## Who owns what
| Files | Owner |
|---|---|
| `mship-liquid/src/{render,offscreen}*`, shaders, the bench | renderer |
| `mship-liquid/src/theme.rs`, `theme.toml` | theme |
| `mship-liquid/src/font.rs`, `fonts/` | font |
| `mship-home/src/ui/`, `model.rs`, `icons.rs` | UI |
| `mship-home/src/{backend,broker,sim,main,daemon,input}*`, the GTK shell's `--page`, `docs/` | platform |
| Skia in the images: `yocto/` recipe, `docs/skia.md` | skia |
| renaming in `mship-core`, `mothershipd`, `mship`, `mship-system` | renaming |

`scene.rs`, `geom.rs`, `daemon.rs`, `model.rs`, `input.rs` and `App`'s functions are the borders: a change there is told to everybody
it concerns first.

## Renaming
The user's name is a setting of the VM, `name` in `/var/lib/mothership/config/vms/<id>.json`, next to its memory limit: outside the
VM's folder, which belongs to its package, and gone with the VM. `vm.rename {vm, name}`; an empty name goes back to the package's.
Id and folder never change.
