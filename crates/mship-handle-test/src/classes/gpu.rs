//! mship.gpu: every context type the test VM's slot asks for works in the guest, by its result: pixels the GPU drew, read
//! back; fences that come after the work; a type that isn't offered is refused.

use serde_json::{Value, json};

use super::display::{Verdict, done, eye, fail, guest, slot, token};
use crate::{Case, Ctx, Level, Outcome};

macro_rules! case {
    ($level:ident $name:literal, $what:literal, $f:ident) => {
        Case { name: $name, what: $what, level: Level::$level, run: |c| done($f(c)) }
    };
}

pub fn cases() -> Vec<Case> {
    vec![
        case!(Host "the handle names its context types", "VMs can't tell which graphics they may use", handle_caps),
        Case { name: "gpu: a picture drawn by the native context", what: "graphics in a VM are broken or missing", level: Level::Data, run: |c| {
            let dir = c.vm().dir;
            done(native_draw(c, &mut || eye::gpu_ns(&dir)))
        } },
        case!(Data "every context type of the slot is offered", "a VM falls back to slow graphics or none", offered_types),
        case!(Data "other context types are refused cleanly", "a guest that tries another driver hangs", refused),
        case!(Data "it is the phone's GPU, not software", "graphics in a VM are very slow", real_gpu),
        case!(Data "fences", "flicker and half-drawn pictures in a VM", fences),
        case!(Data "virgl: a clear, read back", "a desktop VM's boot screen and OpenGL fallback are broken", virgl_clear),
        case!(Data "cross-domain: buffer layouts of the host's gralloc", "Android's pictures are skewed", layouts),
    ]
}

/// The contract's context types and their capsets (virtgpu_drm.h, rutabaga).
const TYPES: &[(&str, &[u64])] = &[("drm", &[6]), ("cross-domain", &[5]), ("virgl", &[1, 2]), ("gfxstream-vulkan", &[3]), ("gfxstream-gles", &[8]), ("gfxstream-composer", &[9]), ("venus", &[4])];
const LAUNCH: &str = "mship-launch/src/android.rs, linux.rs: crosvm's --gpu context-types=";

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

fn asked(c: &dyn Ctx) -> Result<Vec<String>, Outcome> {
    let s = slot(c, "mship.gpu").ok_or_else(|| fail("the test VM's vm.json has no mship.gpu slot", "the test VM's package"))?;
    Ok(strings(&s["params"]["context_types"]))
}

fn capsets(c: &mut dyn Ctx) -> Result<Vec<u64>, Outcome> {
    Ok(guest(c, "gpu.offered", json!({}))?["capsets"].as_array().into_iter().flatten().filter_map(|v| v.as_u64()).collect())
}

/// The context types the guest's device offers.
pub fn offered(c: &mut dyn Ctx) -> Result<Vec<String>, Outcome> {
    let sets = capsets(c)?;
    Ok(TYPES.iter().filter(|t| t.1.iter().any(|i| sets.contains(i))).map(|t| t.0.to_string()).collect())
}

/// NotHere unless the device offers it (`offered_types` says whether it must).
fn needs(c: &mut dyn Ctx, t: &str) -> Result<(), Outcome> {
    if offered(c)?.iter().any(|o| o == t) { Ok(()) } else { Err(Outcome::NotHere { why: format!("this test VM's GPU offers no {t}") }) }
}

fn handle_caps(c: &mut dyn Ctx) -> Verdict {
    let h = c.handles("gpu").into_iter().next().ok_or_else(|| fail("no gpu handle is published", "mothershipd/src/handles.rs builtins()"))?;
    let t = strings(&h["caps"]["context_types"]);
    let unknown: Vec<_> = t.iter().filter(|t| !TYPES.iter().any(|x| x.0 == t.as_str())).collect();
    if t.is_empty() || !unknown.is_empty() || t.iter().any(|t| t == "gfxstream-vulkan") {
        return Err(fail(format!("the handle's context_types are {t:?}: at least one is needed, of the contract's names, without gfxstream-vulkan"), "mothershipd/src/handles.rs builtins()"));
    }
    Ok(format!("{} offers {}", h["id"].as_str().unwrap_or("the GPU"), t.join(", ")))
}

fn offered_types(c: &mut dyn Ctx) -> Verdict {
    let (want, have, sets) = (asked(c)?, offered(c)?, capsets(c)?);
    let missing: Vec<_> = want.iter().filter(|w| !have.contains(w)).collect();
    if !missing.is_empty() {
        return Err(fail(format!("the slot asks for {want:?}, the guest's device offers {have:?} (capsets {sets:?}) and the VM started without {missing:?}"), LAUNCH));
    }
    if have.iter().any(|h| h == "gfxstream-vulkan") {
        return Err(fail("the device offers gfxstream-vulkan, which 1.x reserves", LAUNCH));
    }
    for t in &have {
        for id in TYPES.iter().find(|x| x.0 == t).unwrap().1.iter().filter(|i| sets.contains(i)) {
            let r = guest(c, "gpu.init", json!({"capset": id}))?;
            if r["errno"] != 0 {
                return Err(fail(format!("a {t} context (capset {id}) is offered and can't be created: errno {}", r["errno"]), LAUNCH));
            }
        }
    }
    let more: Vec<_> = have.iter().filter(|h| !want.contains(h)).cloned().collect();
    Ok(format!("contexts of {} created{}", have.join(", "), if more.is_empty() { String::new() } else { format!(" (not asked for: {})", more.join(", ")) }))
}

fn refused(c: &mut dyn Ctx) -> Verdict {
    let sets = capsets(c)?;
    let mut no = vec![];
    for id in (1..=9).chain([63]).filter(|i| !sets.contains(i)) {
        let name = TYPES.iter().find(|t| t.1.contains(&id)).map_or("unknown", |t| t.0);
        let r = guest(c, "gpu.init", json!({"capset": id}))?;
        if r["errno"] != libc::EINVAL {
            return Err(fail(format!("a {name} context (capset {id}) isn't offered; creating one gave errno {} instead of EINVAL", r["errno"]), LAUNCH));
        }
        no.push(name);
    }
    // the device still works
    for id in &sets {
        let r = guest(c, "gpu.init", json!({"capset": id}))?;
        if r["errno"] != 0 {
            return Err(fail(format!("after refused contexts one of capset {id} can't be created any more: errno {}", r["errno"]), "crosvm's log (qemu.log)"));
        }
    }
    no.sort();
    no.dedup();
    Ok(format!("EINVAL for {}, and the offered ones still work", no.join(", ")))
}

fn native_draw(c: &mut dyn Ctx, gpu_ns: &mut dyn FnMut() -> Option<u64>) -> Verdict {
    needs(c, "drm")?;
    let before = gpu_ns();
    let mut px = 0;
    // widths that are and aren't 64 aligned
    for (w, h) in [(512, 512), (1080, 600), (250, 90)] {
        let r = guest(c, "gpu.native_draw", json!({"w": w, "h": h, "token": token()}))?;
        if r["wrong"] != 0 || r["pixels"].as_u64() != Some(w * h) {
            return Err(fail(format!("{w}x{h} drawn by the GPU: {} of {} pixels are wrong, the first: {}", r["wrong"], r["pixels"], r["first"]),
                "virglrenderer's msm renderer (GEM_SUBMIT), the memory type of mapped blobs (a cached mapping of write-combined memory)"));
        }
        px += w * h;
    }
    // counted when the kernel retires the job, a little after its fence
    let mut after = gpu_ns();
    for _ in 0..20 {
        if after.is_none() || after > before {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        after = gpu_ns();
    }
    let time = match (before, after) {
        (a, Some(b)) if b > a.unwrap_or(0) => format!("the host's GPU worked {} us for it", (b - a.unwrap_or(0)) / 1000),
        (_, None) => "the host kernel counts no GPU time per process".into(),
        _ => return Err(fail("the picture is right, and the VM's crosvm used no GPU time: something else drew it", "/proc/<crosvm>/fdinfo drm-engine-gpu")),
    };
    Ok(format!("{px} pixels filled by the GPU's 2D engine through a native context, all right in the guest's memory; {time}"))
}

/// 630 of "qcom,adreno-630.2".
fn adreno(compatible: &str) -> Option<u64> {
    compatible.split('\0').find_map(|c| c.strip_prefix("qcom,adreno-"))?.split('.').next()?.parse().ok()
}

/// The model number of a chip id (0x06030002 -> 630) for GPUs that report no gpu_id.
fn model(gpu: &Value) -> u64 {
    let (id, chip) = (gpu["gpu_id"].as_u64().unwrap_or(0), gpu["chip_id"].as_u64().unwrap_or(0));
    if id > 0 { id } else { (chip >> 24 & 0xff) * 100 + (chip >> 16 & 0xff) * 10 + (chip >> 8 & 0xff) }
}

fn real_gpu(c: &mut dyn Ctx) -> Verdict {
    let compatible = mship_core::device::gpu_devfreq().and_then(|p| std::fs::read_to_string(p.join("device/of_node/compatible")).ok()).unwrap_or_default();
    judge_gpu(&guest(c, "gpu.offered", json!({}))?, adreno(&compatible))
}

fn judge_gpu(o: &Value, host: Option<u64>) -> Verdict {
    let mut said = vec![];
    if !o["gpu"].is_null() {
        let m = model(&o["gpu"]);
        match host {
            Some(h) if h != m => return Err(fail(format!("the native context reports an Adreno {m}, this phone has an Adreno {h}"), "virglrenderer's msm renderer")),
            _ if m == 0 => return Err(fail(format!("the native context reports no GPU: {}", o["gpu"]), "virglrenderer's msm renderer")),
            _ => said.push(format!("the native context drives the Adreno {m}")),
        }
    }
    if let Some(r) = o["virgl_renderer"].as_str() {
        if r.is_empty() || ["llvmpipe", "softpipe", "swrast", "swiftshader"].iter().any(|s| r.to_lowercase().contains(s)) {
            return Err(fail(format!("virgl draws with \"{r}\": software"), "crosvm's EGL (its Mesa driver, /dev/dri access)"));
        }
        said.push(format!("virgl draws with {r}"));
    }
    if said.is_empty() {
        return Err(Outcome::NotHere { why: "neither a native context nor virgl is offered".into() });
    }
    Ok(said.join(", "))
}

fn fences(c: &mut dyn Ctx) -> Verdict {
    needs(c, "drm")?;
    let r = guest(c, "gpu.fences", json!({}))?;
    if r["early"].as_array().is_none_or(|e| !e.is_empty()) {
        return Err(fail(format!("fences signalled before their job's last write: jobs {} of {}", r["early"], r["jobs"]), "crosvm's fence handling, virglrenderer's per-context fences (ring_idx)"));
    }
    if r["last_pixel"] != r["expected_pixel"] {
        return Err(fail(format!("jobs chained by fences ran out of order: the last colour is {}, expected {}", r["last_pixel"], r["expected_pixel"]), "the in-fence of EXECBUFFER, the host's submitqueue"));
    }
    Ok(format!("{} chained jobs: each fence after its job's last write, in order", r["jobs"]))
}

fn virgl_clear(c: &mut dyn Ctx) -> Verdict {
    needs(c, "virgl")?;
    let t = token();
    let rgb = [t as u8 | 1, (t >> 8) as u8, (t >> 16) as u8];
    let r = guest(c, "gpu.virgl_clear", json!({"rgb": rgb}))?;
    if r["wrong"] != 0 || r["pixels"] == 0 {
        return Err(fail(format!("cleared to {rgb:?}: {} of {} pixels are wrong, the first is {}", r["wrong"], r["pixels"], r["first"]), "virglrenderer's GL (crosvm's log)"));
    }
    Ok(format!("{} pixels cleared to {rgb:?} by {} and read back", r["pixels"], r["renderer"].as_str().unwrap_or("the host's GL")))
}

fn layouts(c: &mut dyn Ctx) -> Verdict {
    needs(c, "cross-domain")?;
    // the panel's width and others off the 64 pixel grid
    let panel = mship_core::device::panel().map_or(1080, |p| p.width);
    let r = guest(c, "gpu.layouts", json!({"widths": [panel, 64, 250, 1001, 1366]}))?;
    let l = r.as_array().filter(|l| l.len() == 5).ok_or_else(|| fail(format!("no layouts: {r}"), "the guest's gpu.rs"))?;
    let n = |v: &Value, k: &str| v[k].as_u64().unwrap_or(0);
    for v in l {
        let w = n(v, "w");
        let bad = if n(v, "stride") < w * 4 || n(v, "need") > n(v, "size") {
            "doesn't hold the picture"
        } else if v["modifier"] != 0 {
            "isn't linear, as asked"
        } else if v["written"] != true {
            "loses what the guest writes into it"
        } else if !v["import"].is_null() {
            "can't be given to another context"
        } else {
            continue;
        };
        return Err(fail(format!("a buffer {w} pixels wide {bad}: {v}"), "crosvm's minigbm (msm backend), rutabaga's cross_domain"));
    }
    Ok(format!("rows of {} bytes for widths {}", l.iter().map(|v| v["stride"].to_string()).collect::<Vec<_>>().join(", "), l.iter().map(|v| v["w"].to_string()).collect::<Vec<_>>().join(", ")))
}

#[cfg(test)]
mod tests {
    use super::super::display::tests::{Fake, Fault, failed};
    use super::*;

    fn fake(change: &[(&str, Value)]) -> Fake {
        let f = Fake::new(Fault::None);
        let mut w = f.0.lock().unwrap();
        let lay = |w: u64, s: u64| json!({"w": w, "stride": s, "size": s * 64, "need": s * 63 + w * 4, "modifier": 0, "written": true, "import": null});
        let mut put = |k: &str, v: Value| w.gpu.insert(k.into(), v);
        put("gpu.offered", json!({"capsets": [5, 6], "gpu": {"gpu_id": 630, "chip_id": 0x0603_0002}, "virgl_renderer": null}));
        put("gpu.init", json!({"errno": 22}));
        put("gpu.init {\"capset\":5}", json!({"errno": 0}));
        put("gpu.init {\"capset\":6}", json!({"errno": 0}));
        put("gpu.fences", json!({"jobs": 3, "early": [], "last_pixel": [3, 63, 85], "expected_pixel": [3, 63, 85]}));
        put("gpu.virgl_clear", json!({"pixels": 16000, "wrong": 0, "first": [1, 2, 3], "renderer": "FD630"}));
        put("gpu.layouts", json!([lay(1080, 4352), lay(64, 256), lay(250, 1024), lay(1001, 4096), lay(1366, 5632)]));
        for (k, v) in change {
            put(k, v.clone());
        }
        drop(w);
        f
    }

    fn run(change: &[(&str, Value)], case: fn(&mut dyn Ctx) -> Verdict) -> Outcome {
        done(case(&mut fake(change)))
    }

    #[test]
    fn a_good_gpu_passes() {
        for f in [handle_caps, offered_types, refused, fences, layouts] {
            let o = run(&[], f);
            assert!(matches!(o, Outcome::Pass { .. }), "{o:?}");
        }
        assert!(matches!(run(&[], virgl_clear), Outcome::NotHere { .. }));
        assert!(matches!(run(&[("gpu.offered", json!({"capsets": [1, 2, 5, 6]}))], virgl_clear), Outcome::Pass { .. }));
    }

    #[test]
    fn each_fault_is_seen() {
        let all: [(&str, Value, fn(&mut dyn Ctx) -> Verdict, &str); 9] = [
            // the refused context of 2026-12
            ("gpu.init {\"capset\":6}", json!({"errno": 22}), offered_types, "can't be created: errno 22"),
            ("gpu.offered", json!({"capsets": [5]}), offered_types, "started without [\"drm\"]"),
            ("gpu.offered", json!({"capsets": [3, 5, 6]}), offered_types, "gfxstream-vulkan"),
            ("gpu.init", json!({"errno": 0}), refused, "instead of EINVAL"),
            ("gpu.init {\"capset\":5}", json!({"errno": 5}), refused, "any more"),
            ("gpu.fences", json!({"jobs": 3, "early": [2], "last_pixel": 1, "expected_pixel": 1}), fences, "before their job's last write"),
            ("gpu.fences", json!({"jobs": 3, "early": [], "last_pixel": [1, 63, 85], "expected_pixel": [3, 63, 85]}), fences, "out of order"),
            ("gpu.fences", json!("the fence did not signal in 2 s"), fences, "did not signal"),
            ("gpu.layouts", json!([{"w": 1080, "stride": 4000}, 0, 0, 0, 0]), layouts, "doesn't hold"),
        ];
        for (k, v, f, word) in all {
            let o = run(&[(k, v)], f);
            assert!(failed(&o, word), "{word}: {o:?}");
        }
    }

    #[test]
    fn drawing_needs_right_pixels_and_gpu_time() {
        // the fake answers one size only: the first wrong answer is enough
        let wrong = json!({"pixels": 262144, "wrong": 9, "first": {"x": 1}});
        assert!(failed(&done(native_draw(&mut fake(&[("gpu.native_draw", wrong)]), &mut || Some(1))), "9 of 262144"));
        struct Echo(Fake);
        impl Ctx for Echo {
            fn handles(&self, c: &str) -> Vec<Value> { self.0.handles(c) }
            fn guest(&mut self, c: &str, a: Value) -> Result<Value, String> {
                if c == "gpu.native_draw" { Ok(json!({"pixels": a["w"].as_u64().unwrap() * a["h"].as_u64().unwrap(), "wrong": 0})) } else { self.0.guest(c, a) }
            }
            fn attach(&mut self, _: &str) -> Result<(), String> { Ok(()) }
            fn detach(&mut self, _: &str) -> Result<(), String> { Ok(()) }
        }
        let mut n = 0;
        assert!(native_draw(&mut Echo(fake(&[])), &mut || { n += 5000; Some(n) }).unwrap().contains("worked 5 us"));
        assert!(failed(&done(native_draw(&mut Echo(fake(&[])), &mut || Some(7))), "no GPU time"));
    }

    #[test]
    fn which_gpu() {
        assert_eq!(adreno("qcom,adreno-630.2\0qcom,adreno\0"), Some(630));
        assert_eq!(model(&json!({"gpu_id": 0, "chip_id": 0x0605_0002})), 650);
        let o = |r: Value| json!({"gpu": {"gpu_id": 630, "chip_id": 0}, "virgl_renderer": r});
        assert!(judge_gpu(&o(json!("FD630")), Some(630)).is_ok());
        assert!(failed(&done(judge_gpu(&o(Value::Null), Some(650))), "Adreno 650"));
        assert!(failed(&done(judge_gpu(&o(json!("llvmpipe (LLVM 20)")), Some(630))), "software"));
    }
}
