//! mship.gpu, the guest side of its tests: each context type used without Mesa, by plain ioctls (the test guest stays
//! one small static binary).

pub mod cross;
pub mod native;
pub mod virgl;
pub mod virtgpu;

use serde_json::{Value, json};

use super::display::drm::Card;
use super::display::pattern;
use native::{Native, Rect, finish};
use virtgpu::{self as vg, step};

/// A render node of its own: one file has one context.
pub fn render() -> Result<Card, String> {
    let n = vg::nodes()?.1;
    step(&n, Card::open(&n))
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        "offered" => offered(),
        "init" => init(args),
        "native_draw" => native_draw(args),
        "fences" => fences(),
        "virgl_clear" => virgl_clear(args),
        "layouts" => layouts(args),
        _ => Err(format!("gpu.{command}: not a command")),
    }
}

/// What the device offers: the capsets, the GPU behind the native context, the GL renderer behind virgl.
fn offered() -> Result<Value, String> {
    let c = render()?;
    let mask = vg::capsets(&c);
    let has = |id: u32| mask >> id & 1 == 1;
    let gpu = if has(vg::DRM) { native::gpu_caps(&c).map(|g| json!({"gpu_id": g.gpu_id, "chip_id": g.chip_id})).unwrap_or(Value::Null) } else { Value::Null };
    Ok(json!({
        "capsets": (0..64).filter(|i| mask >> i & 1 == 1).collect::<Vec<u32>>(),
        "blobs": vg::param(&c, 3) == 1, "host_visible": vg::param(&c, 4) == 1, "context_init": vg::param(&c, 6) == 1,
        "gpu": gpu, "virgl_renderer": if has(vg::VIRGL2) { json!(virgl::renderer(&c)?) } else { Value::Null },
    }))
}

/// Create a context of a capset: {"errno": 0} or the refusal's number.
fn init(args: &Value) -> Result<Value, String> {
    let id = args["capset"].as_u64().ok_or("capset?")? as u32;
    let r = vg::context(&render()?, id, 0);
    Ok(json!({"errno": r.err().and_then(|e| e.raw_os_error()).unwrap_or(0)}))
}

/// The GPU draws the test picture into a native buffer; the guest's CPU reads it back.
fn native_draw(args: &Value) -> Result<Value, String> {
    let (w, h) = (args["w"].as_u64().unwrap_or(500) as u32, args["h"].as_u64().unwrap_or(500) as u32);
    let token = args["token"].as_u64().ok_or("token?")?;
    let mut n = Native::open(render()?)?;
    let stride = (w * 4).next_multiple_of(256);
    let mut dst = n.bo(stride as u64 * h as u64, false)?;
    dst.map.bytes_mut().fill(0);
    let (t0, rects) = (n.timestamp()?, native::cells(w, h, token));
    let (f, cs) = n.draw(&dst, stride, &rects, 1, None)?;
    finish(&f)?;
    let caps = (n.caps.gpu_id, n.caps.chip_id);
    if Native::done_word(&cs) != 1 {
        return Err("the fence signalled, but the GPU's last write is not there".into());
    }
    let (wrong, first) = compare(dst.map.bytes(), w, h, stride as usize, token);
    let ticks = n.timestamp()?.wrapping_sub(t0);
    // stays open while this guest runs: the host counts the GPU's time per open context, and forgets it with the context
    std::mem::forget(n);
    Ok(json!({"pixels": w * h, "wrong": wrong, "first": first, "gpu_ticks": ticks, "gpu_id": caps.0, "chip_id": caps.1}))
}

/// Pixels of an XRGB8888 image that are not the test picture's, and the first of them.
fn compare(b: &[u8], w: u32, h: u32, stride: usize, token: u64) -> (u32, Value) {
    let (mut wrong, mut first) = (0, Value::Null);
    for y in 0..h {
        // a row at once: the memory is uncached
        let row = b[y as usize * stride..][..w as usize * 4].to_vec();
        for x in 0..w {
            let got = [row[x as usize * 4 + 2], row[x as usize * 4 + 1], row[x as usize * 4]];
            let want = pattern::rgb(x, y, w, h, token);
            if got != want {
                wrong += 1;
                if first.is_null() {
                    first = json!({"x": x, "y": y, "expected": want, "got": got});
                }
            }
        }
    }
    (wrong, first)
}

/// Three jobs, each waiting for the one before by a fence: every fence comes after its job's last write, in order.
fn fences() -> Result<Value, String> {
    let mut n = Native::open(render()?)?;
    let (w, h, stride) = (1024, 1024, 4096);
    let dst = n.bo(stride as u64 * h as u64, false)?;
    let mut prev: Option<std::os::fd::OwnedFd> = None;
    let mut jobs = vec![];
    for i in 0..3u32 {
        // full-size fills: long enough that a fence which signals at once is seen
        let rects: Vec<Rect> = (0..64).map(|k| Rect { x: 0, y: 0, w, h, rgb: [i as u8 + 1, k, 0x55] }).collect();
        let (f, cs) = n.draw(&dst, stride, &rects, i + 1, prev.as_ref())?;
        prev = Some(step("a fence's second reference", f.try_clone())?);
        jobs.push((f, cs));
    }
    let mut early = vec![];
    for (i, (f, cs)) in jobs.iter().enumerate() {
        finish(f)?;
        if Native::done_word(cs) != i as u32 + 1 {
            early.push(i + 1);
        }
    }
    let last = &dst.map.bytes()[..4];
    Ok(json!({"jobs": jobs.len(), "early": early, "last_pixel": [last[2], last[1], last[0]], "expected_pixel": [3, 63, 0x55]}))
}

/// The host's GL clears a resource; read back through the transfer path.
fn virgl_clear(args: &Value) -> Result<Value, String> {
    let c = render()?;
    virgl::context(&c)?;
    let rgb: Vec<u8> = args["rgb"].as_array().into_iter().flatten().filter_map(|v| v.as_u64()).map(|v| v as u8).collect();
    let rgb: [u8; 3] = rgb.try_into().map_err(|_| "rgb?")?;
    // a width that isn't 64 aligned
    let mut t = virgl::Texture::new(&c, 250, 64)?;
    t.map.bytes_mut().fill(0x11);
    t.upload(&c)?;
    t.clear(&c, rgb)?;
    t.map.bytes_mut().fill(0);
    t.read_back(&c)?;
    let px: Vec<[u8; 3]> = t.map.bytes()[..250 * 64 * 4].chunks_exact(4).map(|p| [p[2], p[1], p[0]]).collect();
    let wrong = px.iter().filter(|p| p.iter().zip(rgb).any(|(a, b)| a.abs_diff(b) > 1)).count();
    Ok(json!({"pixels": px.len(), "wrong": wrong, "first": px[0], "renderer": virgl::renderer(&c).unwrap_or_default()}))
}

/// Host-allocated buffers at several widths: a layout that holds the image, memory the guest can write, and the same
/// buffer opened by another context.
fn layouts(args: &Value) -> Result<Value, String> {
    let xr24 = pattern::fourcc(b"XR24");
    let mut x = cross::Cross::open(render()?)?;
    let h = 64;
    let mut out = vec![];
    for w in args["widths"].as_array().into_iter().flatten().filter_map(|v| v.as_u64()).map(|v| v as u32) {
        let l = x.layout(w, h, xr24, cross::SCANOUT | cross::RENDERING | cross::LINEAR)?;
        let (handle, _, mut m) = x.buffer(&l).map_err(|e| format!("{w}x{h}: {e}"))?;
        let need = l.offset as u64 + l.stride as u64 * (h as u64 - 1) + w as u64 * 4;
        let mut ok = false;
        if l.stride >= w * 4 && need <= l.size {
            pattern::draw(&mut m.bytes_mut()[l.offset as usize..], w, h, l.stride as usize, xr24, w as u64);
            ok = compare(&m.bytes()[l.offset as usize..], w, h, l.stride as usize, w as u64).0 == 0;
        }
        // another context's view, as Mesa importing a gralloc buffer
        let other = render()?;
        let shared = step("sharing a cross-domain buffer", x.card.export(handle)).and_then(|fd| step("importing it", other.import(&fd)));
        out.push(json!({"w": w, "stride": l.stride, "size": l.size, "need": need, "modifier": l.modifier, "written": ok, "import": shared.err()}));
        x.card.close(handle);
    }
    Ok(json!(out))
}
