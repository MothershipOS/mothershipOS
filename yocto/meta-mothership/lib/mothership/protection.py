"""What protects each speaker of a phone (docs/contracts/mship.audio-1.md, "Protection"): its audio.json against the port's
sources. No build for a phone that offers a speaker, or lets one be reached, without a complete answer.

The entries themselves are read as crates/mship-core/src/protection.rs reads them on the phone: both have to refuse
crates/mship-core/tests/protection-cases.json."""
import glob
import json
import os
import re

INTERNAL, EXTERNAL, INPUTS = ("speaker", "earpiece"), ("headphones",), ("mic", "headset_mic")
BASIS = ("written", "vendor", "measured")
KINDS = {"smart_amp": ("state", "gate", "evidence"), "audio_dsp": ("state", "gate", "evidence"),
         "fixed_limit": ("limits", "gate", "evidence"), "none": ("why",)}


class Wrong(Exception):
    pass


def said(v, what):
    if not isinstance(v, str):
        raise Wrong("%s: expected words" % what)
    if not v.strip() or "TODO" in v:
        raise Wrong("%s is not filled in: %r" % (what, v))


def fields(v, names, what):
    """An object with exactly these fields"""
    if not isinstance(v, dict):
        raise Wrong("%s: expected an object" % what)
    for n in v:
        if n not in names:
            raise Wrong("%s: unknown field %s" % (what, n))
    for n in names:
        if n not in v:
            raise Wrong("%s: missing field %s" % (what, n))


def nodes(v):
    v = [v] if isinstance(v, str) else v
    if not isinstance(v, list) or not v:
        raise Wrong("no node")
    for n in v:
        said(n, "node")
    return v


def answer(p, host_only):
    """One `protection` of a transducer in the phone"""
    if not isinstance(p, dict):
        raise Wrong("protection: expected an object with a kind")
    if "kind" not in p:
        raise Wrong("protection: missing field kind")
    kind = p["kind"]
    if kind not in KINDS:
        raise Wrong("protection: unknown variant %r, expected one of %s" % (kind, ", ".join(KINDS)))
    fields(p, ("kind",) + KINDS[kind], "protection")
    if kind == "none":
        said(p["why"], "why")
        return
    evidence, gate = p["evidence"], p["gate"]
    fields(evidence, ("basis", "doc", "note"), "evidence")
    if evidence["basis"] not in BASIS:
        raise Wrong("evidence: unknown variant %r of basis, expected one of %s" % (evidence["basis"], ", ".join(BASIS)))
    said(evidence["doc"], "evidence.doc")
    said(evidence["note"], "evidence.note")
    if kind == "fixed_limit":
        limits = p["limits"]
        if not isinstance(limits, dict) or not limits:
            raise Wrong("fixed_limit without limits")
        for n, v in limits.items():
            said(n, "limits")
            if type(v) is not int:
                raise Wrong("limits: %s: expected a whole number" % n)
        if evidence["basis"] == "written" and not host_only:
            raise Wrong("a fixed limit needs evidence of basis vendor or measured: nothing watches it while it plays")
    else:
        said(p["state"], "state")
    if kind == "fixed_limit" and isinstance(gate, dict) and "hardware" in gate:
        fields(gate, ("hardware",), "gate")
        said(gate["hardware"], "gate.hardware")
    else:
        fields(gate, ("patch", "option"), "gate")
        said(gate["patch"], "gate.patch")
        said(gate["option"], "gate.option")


def entry(k, v):
    """An output's nodes. Raises Wrong for one that doesn't say what protects it, completely"""
    if not isinstance(v, dict) or v.get("protection") is None:
        raise Wrong("it doesn't say what protects it (\"protection\")")
    p = v["protection"]
    if k in EXTERNAL:
        fields(v, ("node", "protection"), k)
        if p != "external":
            raise Wrong("protection: unknown variant, expected external")
        return nodes(v["node"])
    answer(p, False)
    if p["kind"] == "none":
        if "node" in v:
            raise Wrong("protection none and a node: an output nothing protects has none")
        fields(v, ("protection",), k)
        return []
    if "node" not in v:
        raise Wrong("no node")
    fields(v, ("node", "protection"), k)
    return nodes(v["node"])


def host(v):
    if not isinstance(v, dict) or v.get("protection") is None:
        raise Wrong("it doesn't say what protects it (\"protection\")")
    fields(v, ("pcm", "protection"), "host_only")
    said(v["pcm"], "pcm")
    if isinstance(v["protection"], dict) and v["protection"].get("kind") == "none":
        raise Wrong("protection none: then no program may play there, and it has no entry")
    answer(v["protection"], True)
    return [v["pcm"]]


def voice(v):
    """The speech path of calls: names of the sound card's PCM and controls"""
    fields(v, ("pcm", "output", "volume", "mic", "state"), "voice")
    out, volume = v["output"], v["volume"]
    reaches = tuple(k for k in ("earpiece", "speaker", "headset") if isinstance(out, dict) and k in out)
    if not reaches:
        raise Wrong("it reaches no output")
    fields(out, ("control",) + reaches, "output")
    fields(volume, ("control",) + reaches, "volume")
    for w in [v["pcm"], v["mic"], v["state"], volume["control"]] + list(out.values()):
        said(w, "voice")
    for k in reaches:
        s = volume[k]
        if not isinstance(s, list) or len(s) < 2 or any(type(x) is not int for x in s) or s[0] < 0 or any(a >= b for a, b in zip(s, s[1:])):
            raise Wrong("volume: expected %s [lowest, ..., highest]" % k)


def read(conf):
    """({output: nodes}, [what is wrong]). conf: audio.json as an object; host_only names are `host_only <name>`"""
    out, bad = {}, []

    def take(name, f, *a):
        try:
            out[name] = f(*a)
        except Wrong as e:
            bad.append("%s: %s" % (name, e))
    for k, v in conf.items():
        if k == "_doc":
            continue
        elif k == "voice":
            try:
                voice(v)
            except Wrong as e:
                bad.append("voice: %s" % e)
        elif k == "host_only" and isinstance(v, dict):
            for n, h in v.items():
                take("host_only " + n, host, h)
        elif k in INTERNAL + EXTERNAL:
            take(k, entry, k, v)
        elif k in INPUTS:
            take(k, nodes, v)
        else:
            bad.append("%s: not in the contract" % k)
    return out, bad


# ---------------------------------------------------------------- against the port

def text(path):
    with open(path, errors="replace") as f:
        return f.read()


def heading(line):
    """A heading's anchor as GitHub makes it"""
    return re.sub(r"[^\w\- ]", "", line.lstrip("#").strip().lower()).replace(" ", "-")


def evidence_is_there(dev, e):
    path, _, anchor = e["doc"].partition("#")
    p = os.path.normpath(dev + "/" + path)
    if not p.startswith(os.path.normpath(dev) + "/") or not os.path.isfile(p):
        return "its evidence %s isn't in the port" % path
    if not anchor or anchor not in [heading(x) for x in text(p).splitlines() if x.startswith("#")]:
        return "%s has no heading #%s" % (path, anchor)


def gate_is_there(dev, common, p):
    """Its patch, the controls in it and the option that builds it"""
    gate, controls = p["gate"], [p["state"]] if "state" in p else list(p["limits"])
    if "hardware" in gate:
        return None
    found = [f for f in ("%s/kernel/%s/%s" % (dev, d, gate["patch"]) for d in ("patches", "drivers")) if os.path.isfile(f)]
    if os.path.basename(gate["patch"]) != gate["patch"] or not found:
        return "its gate %s is no file of the port's kernel/patches or kernel/drivers" % gate["patch"]
    t = text(found[0])
    adds = "\n".join(x[1:] for x in t.splitlines() if x.startswith("+") and not x.startswith("+++")) if found[0].endswith(".patch") else t
    for c in controls:
        if '"%s"' % c not in adds:
            return "%s doesn't make the control \"%s\"" % (gate["patch"], c)
    options = "\n".join(text(f) for f in glob.glob(dev + "/kernel/configs/*-host.config") + common)
    if not re.search(r"^%s=[ym]$" % re.escape(gate["option"]), options, re.M):
        return "its gate isn't built: %s isn't set in the port's kernel options" % gate["option"]


def ucm_outputs(rootfs):
    """[(file, device, has a plug)] of every playback device of the port's UCM profiles"""
    out = []
    for p in sorted(glob.glob(rootfs + "/usr/share/alsa/ucm2/**/*.conf", recursive=True)):
        t = re.sub(r"^\s*#.*$", "", text(p), flags=re.M)
        parts = re.split(r'^\s*SectionDevice\s*\.\s*(?:"([^"]+)"|(\S+))', t, flags=re.M)
        for q, bare, body in zip(parts[1::3], parts[2::3], parts[3::3]):
            if re.search(r"\bPlaybackPCM\b", body):
                out.append((os.path.basename(p), q or bare, bool(re.search(r"\bJackControl\b", body))))
    return out


def reachable(rootfs, named):
    """Outputs that audio.json doesn't name, and jacks without a plug. named: {output: nodes}"""
    out, known = [], {n for k, v in named.items() if not k.startswith("host_only") for n in v}
    external = {n for k in EXTERNAL for n in named.get(k, [])}
    for f, device, plug in ucm_outputs(rootfs):
        end = "__%s__sink" % re.sub(r"[^A-Za-z0-9]", "_", device)
        mine = [n for n in known if n.endswith(end)]
        if not mine:
            out.append("%s: PipeWire makes an output of \"%s\" and audio.json doesn't name it" % (f, device))
        elif external & set(mine) and not plug:
            out.append("%s: \"%s\" is external in audio.json and has no JackControl: a speaker in the phone needs a protection" % (f, device))
    for p in sorted(glob.glob(rootfs + "/etc/wireplumber/**/*.conf", recursive=True) + glob.glob(rootfs + "/etc/pipewire/**/*.conf", recursive=True)):
        t = re.sub(r"^\s*#.*$", "", text(p), flags=re.M)
        base = os.path.basename(p)
        out += ["%s: names the output %s, which audio.json doesn't" % (base, n) for n in sorted(set(re.findall(r"alsa_output\.[\w.\-]+", t)) - known)]
        if re.search(r"api\.alsa\.(pcm\.sink|path)", t):
            out.append("%s: makes an output of its own on an ALSA device; PipeWire's outputs come from the UCM profile" % base)
    for p in ("/etc/asound.conf", "/etc/alsa"):
        if os.path.exists(rootfs + p):
            out.append("%s: programs would play past audio.json; the outputs belong into the UCM profile" % p)
    return out


def mistakes(top, device, offered=None):
    """What stops a build: [text]. offered: the handles the port's handles.json provides"""
    dev = "%s/devices/%s" % (top, device)
    return port(dev, [top + "/kernel/configs/common.config"], offered)


def port(dev, common=(), offered=None):
    rootfs = dev + "/rootfs"
    etc = rootfs + "/etc/mothership/"

    def conf(name):
        if not os.path.exists(etc + name):
            return None
        with open(etc + name) as f:
            v = json.load(f)
        return v if isinstance(v, dict) else {}
    if offered is None:
        offered = []
        if os.path.exists(dev + "/handles.json"):
            with open(dev + "/handles.json") as f:
                offered = list(json.load(f))
    try:
        a = conf("audio.json")
        named, bad = read(a or {})
        dp = (conf("device.json") or {}).get("dp_audio")
    except ValueError as e:
        return ["not JSON: %s" % e]
    out = ["audio.json: " + b for b in bad]
    for k in INTERNAL:
        if "audio:" + k in offered and not named.get(k) and not any(b.startswith(k + ":") for b in bad):
            out.append("audio:%s is in handles.json and audio.json %s" % (k, "says that nothing protects it" if k in named else "doesn't name it"))
    for k in named:
        e = a["host_only"][k[10:]] if k.startswith("host_only ") else a[k]
        p = e.get("protection") if isinstance(e, dict) else None
        if isinstance(p, dict) and p["kind"] != "none":
            out += ["audio.json: %s: %s" % (k, w) for w in (gate_is_there(dev, [c for c in common if os.path.exists(c)], p), evidence_is_there(dev, p["evidence"])) if w]
    # a name that failed above isn't reported twice
    for k in INTERNAL + EXTERNAL:
        if k not in named and a and isinstance(a.get(k), dict) and a[k].get("node"):
            named[k] = [a[k]["node"]] if isinstance(a[k]["node"], str) else a[k]["node"]
        elif k not in named and a and isinstance(a.get(k), (str, list)):
            named[k] = [a[k]] if isinstance(a[k], str) else a[k]
    out += reachable(rootfs, named)
    for m in (dp or {}).get("mixer", []):
        if not re.search(r"display.?port|hdmi|\bdp\b", str(m[0]), re.I):
            out.append("device.json: dp_audio routes to \"%s\", which isn't an external display" % m[0])
    return out
