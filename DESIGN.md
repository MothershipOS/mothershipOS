# mothershipOS home: design

The touch UI in liquid glass: a home screen with one large pill per VM, and the VMs' pages. Everything a frame shows is drawn
by the GPU. The rest of the shell (settings, store, terminal, a VM's hardware) stays in the GTK shell for now and opens from
here.

## Parts
| Crate | What | Knows |
|---|---|---|
| `mship-liquid` | theme, scene, fonts, springs, the GLES renderer, pictures without a window | GLES; no window system, no mothershipd |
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
GLES 3 through EGL, not Vulkan: both phones already run freedreno's GL for the presenter, one EGL context serves a Wayland
surface and a GBM one, and a frame is a handful of draws, so Vulkan's gains (many draws, many threads) don't apply. Blend2D
draws on the CPU only and was ruled out.

The CPU does layout, input and state. Glyph bitmaps and icons are uploaded once. Motion is uniforms: the drops of a changing text
get their start and end once, the vertex shader moves them.

| Pass | Target | When |
|---|---|---|
| background and its blur pyramid | 1/2 .. 1/16 of the screen | once per size and theme |
| text fields (drops added up, half float) | an atlas, each line its own region | only lines that changed or flow |
| backdrop of a sheet and its pyramid | 1/2 .. 1/16 | when a sheet opens or the page below changes |
| the screen: background, glass, text, pictures | full size, one pass | every frame that is due |

One full-size pass, no reading back of it: what a tile GPU (Adreno 630/650) is good at. Glass samples the pyramid, so blur costs
a texture lookup per pixel. Budget on the phone: 8 ms for polaris (60 Hz), 6 ms for the nio (90 Hz). It has to be measured there
(`mship-liquid-bench`); PC numbers say nothing about it.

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
| renaming in `mship-core`, `mothershipd`, `mship`, `mship-system` | renaming |

`scene.rs`, `geom.rs`, `daemon.rs`, `model.rs`, `input.rs` and `App`'s functions are the borders: a change there is told to everybody
it concerns first.

## Renaming
The user's name is a setting of the VM, `name` in `/var/lib/mothership/config/vms/<id>.json`, next to its memory limit: outside the
VM's folder, which belongs to its package, and gone with the VM. `vm.rename {vm, name}`; an empty name goes back to the package's.
Id and folder never change.
