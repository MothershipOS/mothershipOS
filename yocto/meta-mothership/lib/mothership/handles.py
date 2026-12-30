"""The handles a phone has to provide (handles.json) against what it says it has (its handles.json and device.json) and what
the handle tests found on it (its handle-results.json, written by `mship-dev handles`).

As a program, for ./build and `mship-dev handles`: handles.py check|warn|stamp <top> <device>
  check   what stops a build, before it starts (exit 1), a speaker without its protection included (protection.py); warn: what is wrong and ignored, or untested
          (ignored: what the device's device.json gives a reason for not having, and MSHIP_IGNORE_HANDLES)
  stamp   what this tree builds, as `<boot> <system>` (see stamp())
Environment: MSHIP_IGNORE_HANDLES: handles to do without; MSHIP_RELEASE: 1 for a release, which every handle must have
been tested for."""
import fnmatch
import hashlib
import json
import os
import re
import sys
import time

if __package__:
    from . import protection
else:
    import protection


def load(path):
    with open(path) as f:
        return {k: v for k, v in json.load(f).items() if k != "_doc"}


def missing(required, provided, hardware, has_config):
    """{handle: why the phone doesn't have it}. hardware: device.json's; has_config(name): is it in /etc/mothership"""
    out = {}
    for h, r in required.items():
        key, config = r.get("hardware"), r.get("config")
        answer = hardware.get(key) if key else True
        if answer is not True:
            out[h] = answer if isinstance(answer, str) and answer.strip() else "device.json hardware.%s doesn't say why" % key
        elif not (provided.get(h, {}).get("devices") or provided.get(h, {}).get("driver")):
            out[h] = "the device's handles.json doesn't say what provides it"
        elif config and not has_config(config):
            out[h] = "its service has no /etc/mothership/%s" % config
    return out


def known(required, hardware):
    """{handle: why} the port says, in words, that the phone doesn't have. The one list of them: on the phone the same
    answers decide what is offered to VMs (Handle::by_port, crates/mship-core/src/handle.rs)"""
    said = {h: hardware.get(r["hardware"]) for h, r in required.items() if r.get("hardware")}
    return {h: why for h, why in said.items() if isinstance(why, str) and why.strip()}


def unsaid(required, hardware, wake):
    """[what the port doesn't say]: for each handle it has that something can arrive on for a sleeping VM, whether that wakes the
    phone (device.json wake.<reason>: true, or in words why not; docs/hardware-handles.md 2c)"""
    asked = {}
    for h, r in required.items():
        if r.get("wake") and (not r.get("hardware") or hardware.get(r["hardware"]) is True):
            asked.setdefault(r["wake"], []).append(h)
    said = lambda a: a is True or isinstance(a, str) and a.strip()
    return ["device.json: wake.%s isn't said: true, or in words why %s can't wake the sleeping phone" % (k, ", ".join(hs)) for k, hs in asked.items() if not said(wake.get(k))] + \
           ["device.json: unknown wake.%s" % k for k in wake if k not in {r.get("wake") for r in required.values()}]


def unproven(provided, compatibles, modules, driven_by_core=()):
    """{handle: what isn't in the device tree or the kernel}. compatibles: [[compatible]] of the enabled nodes"""
    out = {}
    for h, p in provided.items():
        why = []
        driver = p.get("driver")
        if driver and not modules.has(driver):
            why.append("this kernel has no driver %s" % driver)
        for c in p.get("devices", []):
            nodes = [n for n in compatibles if c in n]
            if not nodes:
                why.append("%s isn't on in the device tree" % c)
            elif not driver and not any(modules.for_compatible(x) or any(fnmatch.fnmatchcase(x, k) for k in driven_by_core) for n in nodes for x in n):
                why.append("this kernel has no driver for %s" % c)
        if why:
            out[h] = "; ".join(why)
    return out


def mistakes(required, provided, ignore):
    """Names that aren't handles: in the device's lists, in what to ignore"""
    return ["the device's handles.json: %s is no handle of handles.json" % h for h in provided if h not in required] + \
           ["--ignore-handles %s: no such handle (handles.json)" % i for i in ignore if not any(match(i, h) for h in required)]


def match(pattern, handle):
    """`audio:mic`; `audio:*`; `*`"""
    return handle.startswith(pattern[:-1]) if pattern.endswith("*") else handle == pattern


def split(gone, ignore):
    """(missing, missing but ignored)"""
    let = {h: w for h, w in gone.items() if any(match(i, h) for i in ignore)}
    return {h: w for h, w in gone.items() if h not in let}, let


def names(text):
    return (text or "").replace(",", " ").split()


def say(gone):
    return "".join("  - %s: %s\n" % x for x in gone.items())


def advice(gone):
    return "To build without them: --ignore-handles %s" % ",".join(gone)


# ---------------------------------------------------------------- tested on the phone

# what each stamp stands for: (folder, names); %s is the device
BOOT = (("kernel", r"sources\.lock\.json|configs/.*"), ("crates/mship-init", r".*"),
        ("yocto/meta-mothership/recipes-bsp/boot-image/files", r"boot\.its"),
        ("devices/%s", r"port\.json|kernel/(patches|configs|drivers|dts)/.*|kernel/stage1\.cmdline|boot/[^/]+\.(dtsi?|json|png)"))
SYSTEM = ((".", r"Cargo\.(toml|lock)|host-layout\.json"), ("crates", r"(?!(mship-dev|mship-handle-test|mship-testguest)/).*"), ("dist", r".*"), ("host", r".*"),
          ("devices/%s", r"rootfs/.*|firmware/firmware\.json|yocto/firmware\.json"))


def boot_inputs(top, device):
    """BOOT and, for a device whose SoC has an EL2 stage (el2/<soc>-EL2), that stage. The same for both targets, as the
    kernel is: it carries the stamp"""
    with open("%s/devices/%s/port.json" % (top, device)) as f:
        el2 = "el2/%s-EL2" % json.load(f)["soc"].lower()
    more = ((el2, r"(?!\.).*"), (".", r"el2-contract\.json")) if os.path.isdir(top + "/" + el2) else ()
    return inputs(top, device, BOOT + more)


def inputs(top, device, part):
    """The files a stamp covers, relative to top, sorted"""
    out = set()
    for folder, names in part:
        folder = folder % device if "%s" in folder else folder
        base = os.path.normpath(top + "/" + folder)
        for d, dirs, files in os.walk(base):
            rel = os.path.relpath(d, base)
            # only where a name can match: devices/<device> also holds kernel trees and dumps
            if rel == ".":
                tops = set(re.findall(r"(?:^|\||\()(\w+)", names)) if names != ".*" and not names.startswith("(?!") else None
                dirs[:] = [x for x in dirs if tops is None or x in tops] if folder != "." else []
            dirs[:] = [x for x in dirs if x not in ("__pycache__", "u-boot-src", "target")]
            for f in files + [x for x in dirs if os.path.islink(d + "/" + x)]:
                r = f if rel == "." else rel + "/" + f
                if re.fullmatch(names, r) and not r.endswith((".md", ".pyc", ".log")):
                    out.add(os.path.normpath(folder + "/" + r))
    return sorted(out)


def digest(top, files):
    h = hashlib.sha256()
    for f in files:
        p = top + "/" + f
        if os.path.islink(p):
            data = b"-> " + os.readlink(p).encode()
        else:
            with open(p, "rb") as i:
                data = i.read()
        h.update(b"%s\0%s\n" % (f.encode(), hashlib.sha256(data).hexdigest().encode()))
    return h.hexdigest()[:12]


def stamp(top, device):
    """What a build of this tree is, for test results: boot (kernel, device tree, initramfs, EL2 stage; the phone says it in
    /proc/version) and system (the programs and files of the root; /usr/share/mothership/build.json)"""
    return {"boot": digest(top, boot_inputs(top, device)), "system": digest(top, inputs(top, device, SYSTEM))}


def shared_sources(top):
    """What the system image is made of: the same for every phone"""
    shared = tuple(x for x in SYSTEM if "%s" not in x[0])
    return digest(top, inputs(top, "", shared + (("yocto", r"layers\.lock|local\.conf"), ("yocto/docker", r".*"), ("yocto/meta-mothership", r".*"))))


def untested(required, handles, results, now):
    """{handle: why its tests don't count} for the `handles` a phone has. results: handle-results.json; now: stamp()"""
    out = {}
    begins = lambda case, starts: any(case.startswith(s) for s in starts)
    for h in handles:
        contract, mine = required[h]["contract"], required[h].get("cases", [])
        others = [s for o, r in required.items() if o != h and r["contract"] == contract for s in r.get("cases", [])]
        rows = [r for r in results.get("cases", []) if "mship." + r["class"] == contract and (begins(r["case"], mine) or not begins(r["case"], others))
                and not any(r["case"].startswith(o + ":") for o in required if o != h)]
        fresh = [r for r in rows if (r.get("boot"), r.get("system")) == (now["boot"], now["system"])]
        of = lambda what: [r for r in fresh if r["result"] == what and not (what == "manual" and r.get("confirmed"))]
        own = [r for r in fresh if r.get("own") and begins(r["case"], mine)] or [r for r in fresh if r.get("own") and r["level"] == "data"]
        more = lambda v: " (and %d more)" % (len(v) - 1) if len(v) > 1 else ""
        if not rows:
            out[h] = "never tested on this phone"
        elif of("fail"):
            out[h] = "failed: %s%s" % (of("fail")[0]["case"], more(of("fail")))
        elif len(fresh) < len(rows):
            old = [r for r in rows if r not in fresh]
            n = lambda what: sum(r["result"] == what for r in old)
            out[h] = "%d of %d cases have a result of another build only (%d passed, %d failed, %d neither), the last of %s" % (
                len(old), len(rows), n("pass"), n("fail"), len(old) - n("pass") - n("fail"), time.strftime("%Y-%m-%d", time.gmtime(max(r.get("at", 0) for r in old))))
        elif own and all(r["result"] == "not_here" for r in own):
            out[h] = "the device says it has it, the tests didn't find it: %s" % own[0]["case"]
        elif of("not_run"):
            out[h] = "not tested: %s%s" % (of("not_run")[0]["case"], more(of("not_run")))
        elif of("manual"):
            out[h] = "to be confirmed by a person: %s%s" % (of("manual")[0]["case"], more(of("manual")))
        elif not any(r["result"] == "pass" or r.get("confirmed") for r in own):
            out[h] = "nothing went through it in a test"
    return out


def is_release():
    return os.environ.get("MSHIP_RELEASE") in ("1", "yes", "true")


def load_optional(path):
    if not os.path.exists(path):
        return {}
    with open(path) as f:
        return json.load(f)


def main(what, top, device):
    if what == "stamp":
        print("%(boot)s %(system)s" % stamp(top, device))
        return 0
    dev = "%s/devices/%s" % (top, device)
    etc = dev + "/rootfs/etc/mothership/"
    required = load(top + "/handles.json")
    provided = load(dev + "/handles.json") if os.path.exists(dev + "/handles.json") else {}
    with open(etc + "device.json") as f:
        said = json.load(f)
    hardware = said.get("hardware", {})
    ignore = names(os.environ.get("MSHIP_IGNORE_HANDLES"))
    wrong = mistakes(required, provided, ignore) + ["speaker protection: " + m for m in protection.mistakes(top, device, provided)] + unsaid(required, hardware, said.get("wake", {}))
    everything = missing(required, provided, hardware, lambda n: os.path.exists(etc + n))
    ignore += known(required, hardware)
    gone, let = split(everything, ignore)
    results = load_optional(dev + "/handle-results.json")
    unsure, let2 = split(untested(required, [h for h in required if h not in everything], results, stamp(top, device)), ignore)
    if what == "warn":
        if let:
            print("WARNING: %s: %d handles are missing and ignored; VMs don't get them:\n%s" % (device, len(let), say(let)), file=sys.stderr, end="")
        if unsure or let2:
            print("WARNING: %s: %d handles aren't shown to work:\n%s" % (device, len(unsure) + len(let2), say({**unsure, **let2})), file=sys.stderr, end="")
        return 0
    stop = dict(gone)
    if wrong:
        print("ERROR: " + "\nERROR: ".join(wrong), file=sys.stderr)
    if gone:
        print("ERROR: %s doesn't provide %d of mothershipOS's handles:\n%s" % (device, len(gone), say(gone)), file=sys.stderr, end="")
    if is_release() and unsure:
        stop.update(unsure)
        print("ERROR: a release for %s, and %d handles aren't shown to work (mship-dev handles):\n%s" % (device, len(unsure), say(unsure)), file=sys.stderr, end="")
    if stop:
        print(advice(stop), file=sys.stderr)
    return 1 if wrong or stop else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:4]))
