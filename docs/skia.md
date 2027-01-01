# Skia

The touch UI draws with Skia on the GPU (`mship-liquid`, crate `skia-safe` 0.159.0). In the images it is built from
pinned source; nothing is downloaded while compiling.

## What is pinned where
| What | Pin | Where |
|---|---|---|
| Skia | rust-skia/skia `be6e1e7c0e0aa59be3cc8fd280ea479ce2c3f000` (tag m159.1), tarball by sha256 | `skia-binaries_0.159.0.bb` |
| the crates that build it | `Cargo.lock` | `recipes-graphics/skia/files/` |
| `gn`, `ninja`, `clang` | the pinned openembedded-core | `yocto/layers.lock` |
| PC only: `skia-binaries-3efd44b091e3bab76a56-x86_64-unknown-linux-gnu-ganesh-gl-jpegd-jpege-pdf.tar.gz` of release 0.159.0 of rust-skia/skia-binaries, 6515166 bytes, sha256 `f16e7284266b52377e485a10e608c5709ef481a369a5ec762d77e02a92513670` | downloaded by the crate's build script, which doesn't check the sum | `target/*/build/skia-bindings-*/out/.cache/` |

## How
- The recipe `skia-binaries` compiles Skia and the bindings (`SKIA_SOURCE_DIR`) and packs them like a release's archive.
  It links a test program against them (package `skia-binaries-smoke`, in no image; run it on a phone to try the driver).
- A recipe with `skia-safe` says `inherit mothership-skia`: it unpacks that archive (`SKIA_BINARIES_URL=file://`).
- It is a recipe of its own so that a change of mothershipOS doesn't compile Skia again. It needs clang: rust-skia passes
  `--target=` to the compiler, which gcc doesn't take, and Skia's fast paths need clang too.

## One program on the phone
`mothershipos` in the images: `./build <target> mothershipos`. The short loop of [dev-workflow.md](dev-workflow.md) (Ubuntu's
cross compiler) has no Skia for the phone's features; add `--features mship-liquid/release-skia` to its `cargo build`, and
the crate downloads the release's `aarch64` archive. That links; a program built so has not run on a phone.

## On and off
On: Ganesh on GLES (`gl`), runtime effects, FreeType and fontconfig, PNG. No feature `egl`: the program hands Skia
`eglGetProcAddress` (`Interface::new_load_with`; `Interface::new_native` finds nothing).
Off, as nothing uses them: PDF, JPEG, WebP, GIF (wuffs), SVG, text shaping and ICU, Vulkan. The PC's archive has PDF and
JPEG too (there is none without), so `crates/mship-liquid/Cargo.toml` asks for them on x86_64 only: don't use them.
Skia's `DEPS` is not used: PNG, zlib and expat are the system's.

## Cost
- Build: 7 min for Skia on the farm (12 jobs), 2 min for `gn` once; both are then in sstate. A program with it: 30 s.
- Size (aarch64, stripped): a program that only draws with Skia is 4.4 MB, nearly all of it Skia; `mship-home` is 8.0 MB.
- It needs `libstdc++`, `libEGL`, `libfreetype`, `libfontconfig`, `libpng16`, `libexpat`. The archive is not in any image.

## Licences
Skia and its `modules/skcms`: BSD-3-Clause (`LICENSE_SKIA` in the archive). rust-skia: MIT. No other third-party source
is compiled in; the system libraries above keep their own. A release has to carry Skia's notice.

## A new version
1. `skia-safe` in `crates/mship-liquid/Cargo.toml` (both lines) and in the recipe's `files/Cargo.toml`; both locks.
2. Rename the recipe; `SKIA_REV` = the commit of the tag in `[package.metadata]` of the crate `skia-bindings`; the
   tarball's sha256; the licence's md5 if it changed.
3. Read the crate's `build_support/` for new GN arguments or sources. `python3 -m unittest discover -s yocto/tests`, then
   `./build <target> skia-binaries`. The PC's archive name and sum above change too.
