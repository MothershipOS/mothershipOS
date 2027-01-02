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

The CPU does layout, input and state. Icons are uploaded once. Motion is uniforms: the drops of a changing text get their start and
end once, the vertex shader moves them.

| Pass | Target | When |
|---|---|---|
| background | full size | once per size and theme |
| blur (of the background, of a page) | 1/4, 1/8, 1/16 of the screen, by halves | with the picture it is made from |
| text field (drops added up) | half float, one atlas for all lines that need it | only lines that are new, changed or flow |
| text light | 1/4 of the atlas | the same |
| text (edge, glow, slope) | 8 bits; a texture a line at rest, a shared one while it flows | the same |
| page (what lies below a sheet) | 1/2 | when a sheet opens, or the page below changes or its text flows |
| screen: background, glass, text, pictures | full size, one pass | every frame that is due |

One full-size pass a frame, no reading back of it and no `saveLayer`: what a tile GPU (Adreno 630/650) is good at. Opacity and the
soft edge of a clip are in each item's own shader. Glass samples the blur steps, so blur costs a few texture lookups per pixel. A
scene at rest is the screen pass alone, and no frame at all when nothing asks for one.

The half floats are RGBA16F: Ganesh doesn't draw into RG16F on GLES. Drops are added up with plain `SrcOver` and an alpha of 0,
because `Plus` on a float target makes Ganesh read the target. Without half floats it is 8 bits and less smooth; which formats were
taken is in the log and in the bench. Software GL is refused (`MSHIP_SOFTWARE_GL=1` allows it, for tests).

Every shader is made before the first frame is shown (`Renderer::warm_up`; a test checks that none is made later). Skia has no cache
on disk for them here, Mesa has its own (`MESA_SHADER_CACHE_DIR`).

Budget on the phone: 8 ms for polaris (60 Hz), 6 ms for the nio (90 Hz). Not measured there yet: `mship-liquid-bench` prints each
pass; PC numbers say nothing about the phone.

**Glass** has thickness: a signed distance to the union of up to 8 rounded rectangles (smooth minimum: they flow together like
drops) gives a height with a curved bevel, that gives a normal, and the normal bends what is behind (by thickness), splits colours
at the edge and catches the light. The light is the theme's `[light]`, moved by `Scene::tilt` (a hook for the phone's tilt). Glass on
glass doesn't see the pixels below it: it takes that glass's colour, its liquid's and its blur as uniforms.

**Liquid text**: a terminal bitmap font, each pixel a drop. A drop is a B-spline, and those of neighbours add up to exactly one: a
straight stroke has a straight edge, corners are round, holes in letters stay open. Smaller drops join pixels that touch only at a
corner. The surface is a level of the sum; the field also gives the slope (highlights) and the light around. A changed text sends its
drops to the new letters; those too many or too few sink or rise, as a whole stroke.

## Keys
- Every key press, from a real keyboard or ours on the screen, is `Input::Stroke(Stroke { typed, mods })`: `Stroke::text("c", mods)` or
  `Stroke::key(Key::Up, mods)`. The text is the letter itself, never a control character: Ctrl is in `mods`.
- Escape is `Key::Escape`; the phone's way back is `Key::Back`. Only the terminal tells them apart, everywhere else both go back.
- `backend/keys.rs` turns keysyms into strokes and knows neither Wayland nor evdev: `translate(keysym, text, mods)`.
- A page asks for the keyboard with `Wish::Keyboard(Some(kind))` and lets go of it with `None`; `keyboard::Kind` is `Text`, `Password`, `Number`,
  `Url` or `Terminal`.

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
