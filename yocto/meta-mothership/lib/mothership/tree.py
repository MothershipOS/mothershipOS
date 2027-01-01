"""What a finished phone is made of, checked before it is on a phone: the system's files with the port's over them,
the initramfs, the kernel's modules and the board's device tree. Each function returns the problems it found."""
import fnmatch
import json
import os
import re
import struct


class Tree:
    """Directories laid over each other (the last one wins), looked into with the phone's own paths and links"""

    def __init__(self, *layers):
        self.layers = [l for l in layers if l]

    def host(self, path, depth=0):
        """The file on the build host behind a path of the phone, or None"""
        if depth > 40:
            return None
        done, parts = "", [p for p in path.split("/") if p not in ("", ".")]
        for i, p in enumerate(parts):
            if p == "..":
                done = os.path.dirname(done)
                continue
            here = done + "/" + p
            at = next((l + here for l in reversed(self.layers) if os.path.lexists(l + here)), None)
            if at is None:
                return None
            if os.path.islink(at):
                to = os.readlink(at)
                to = to if to.startswith("/") else done + "/" + to
                return self.host(to + "/" + "/".join(parts[i + 1:]), depth + 1)
            done = here
        return next((l + done for l in reversed(self.layers) if os.path.lexists(l + done)), None)

    def exists(self, path):
        return self.host(path) is not None

    def files(self, top="/"):
        seen = set()
        for l in reversed(self.layers):
            for d, _, names in os.walk(l + top):
                for n in names:
                    p = os.path.join(d, n)[len(l):].replace("//", "/")
                    if p not in seen:
                        seen.add(p)
                        yield p, os.path.join(d, n)

    def read(self, path):
        h = self.host(path)
        if not h or not os.path.isfile(h):
            return None
        with open(h, errors="replace") as f:
            return f.read()


BIN = ("/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin")
LIB = ("/usr/lib", "/lib")


def program(tree, name):
    return tree.exists(name) if name.startswith("/") else any(tree.exists(d + "/" + name) for d in BIN)


def started_by_us(tree, programs_rs, hardware):
    """The programs mothershipOS's own code starts (mship_core::programs), against the images. hardware: device.json's, for
    those only a phone with that hardware needs (HARDWARE_PROGRAMS)"""
    table = lambda name: re.search(r"pub const %s: .*?= &\[(.*?)\];" % name, programs_rs, re.S)[1]
    need = re.findall(r'"([^"]+)"', table("PROGRAMS"))
    need += [p for p, h in re.findall(r'\("([^"]+)", "([^"]+)"\)', table("HARDWARE_PROGRAMS")) if hardware.get(h) is True]
    return ["mothershipOS starts %s, which is missing" % p for p in need if not program(tree, p)]


# ---------------------------------------------------------------- libraries

def elf_needs(path):
    """(interpreter, [NEEDED], [RUNPATH]) of a 64-bit little-endian ELF file; None for another file"""
    with open(path, "rb") as f:
        b = f.read()
    if b[:6] != b"\x7fELF\x02\x01":
        return None
    phoff, = struct.unpack_from("<Q", b, 32)
    size, count = struct.unpack_from("<HH", b, 54)
    loads, dyn, interp = [], None, None
    for i in range(count):
        kind, _, off, va, _, filesz = struct.unpack_from("<IIQQQQ", b, phoff + i * size)
        if kind == 1:
            loads.append((va, off, filesz))
        elif kind == 2:
            dyn = (off, filesz)
        elif kind == 3:
            interp = b[off:off + filesz].rstrip(b"\0").decode()
    if not dyn:
        return interp, [], []
    tags = [struct.unpack_from("<QQ", b, dyn[0] + i) for i in range(0, dyn[1], 16)]
    strtab = next((v for t, v in tags if t == 5), None)
    base = next((off + strtab - va for va, off, n in loads if va <= strtab < va + n), None)
    text = lambda at: b[base + at:b.index(b"\0", base + at)].decode()
    return interp, [text(v) for t, v in tags if t == 1], [p for t, v in tags if t in (15, 29) for p in text(v).split(":")]


def libraries(tree):
    out = []
    for p, h in tree.files():
        if os.path.islink(h) or not os.path.isfile(h) or p.startswith(("/usr/lib/firmware", "/usr/lib/modules", "/usr/src")):
            continue
        with open(h, "rb") as f:
            if f.read(4) != b"\x7fELF":
                continue
        e = elf_needs(h)
        if e is None:
            out.append("%s: not a program for this phone (not 64-bit little-endian)" % p)
            continue
        interp, needed, runpath = e
        if interp and not tree.exists(interp):
            out.append("%s: its loader %s is missing" % (p, interp))
        dirs = [r.replace("$ORIGIN", os.path.dirname(p)) for r in runpath] + [os.path.dirname(p)] + list(LIB)
        # private libraries of the same project (/usr/lib/<project>/...) are found by its programs' RUNPATH
        if p.startswith("/usr/lib/") and p.count("/") > 3:
            dirs.append("/".join(p.split("/")[:4]))
        out += ["%s: needs %s, which is missing" % (p, n) for n in needed if not any(tree.exists(d + "/" + n) for d in dirs)]
    return out


# ---------------------------------------------------------------- systemd

UNITS = ("/etc/systemd/system", "/usr/lib/systemd/system")


def unit_files(tree):
    """{unit: text with its drop-ins} of every service, socket, timer..."""
    out = {}
    for d in reversed(UNITS):
        for p, _ in tree.files(d):
            rel = p[len(d) + 1:]
            if rel.count("/") == 0 and re.search(r"\.(service|socket|timer|swap|mount|path|target)$", rel):
                out[rel] = tree.read(p) or ""
    for d in reversed(UNITS):
        for p, _ in sorted(tree.files(d)):
            m = re.fullmatch(r"([^/]+)\.d/[^/]+\.conf", p[len(d) + 1:])
            if m and m[1] in out:
                out[m[1]] += "\n" + (tree.read(p) or "")
    return out


def settings(text):
    text = re.sub(r"\\\n\s*", " ", text)
    return [(m[1], m[2].strip()) for m in re.finditer(r"^([A-Z]\w+)\s*=(.*)$", text, re.M)]


# what a shell script or `sh -c` runs that is no program
SHELL = set("""if then else elif fi for while until do done case esac in { } ! [ [[ : . break cd continue echo eval exec exit export
    false getopts kill printf pwd read return set shift test trap true type ulimit umask unset wait local command source function""".split())


def closing(text, i):
    """The index of the ) that ends the ( before i, past quotes and nested ones; len(text) if there is none"""
    depth, quote = 1, []
    while i < len(text):
        c = text[i]
        if c == "\\":
            i += 1
        elif c == "'" and not quote:
            i = text.find("'", i + 1)
            if i < 0:
                return len(text)
        elif c == '"':
            quote.pop() if quote and quote[-1] == depth else quote.append(depth)
        elif c == "(" and (not quote or quote[-1] < depth or text[i - 1] == "$"):
            depth += 1
        elif c == ")" and (not quote or quote[-1] < depth):
            depth -= 1
            if not depth:
                return i
        i += 1
    return len(text)


def flatten(text):
    """(the text with each quoted string, $(...) and $((...)) as one word, [what each $(...) runs])"""
    out, inner, i, quoted = [], [], 0, False
    while i < len(text):
        c = text[i]
        if text.startswith("$((", i):
            end = closing(text, i + 2)
            inner += flatten(text[i + 3:end - 1])[1]        # arithmetic runs nothing itself
            i, c = end, "" if quoted else "0"
        elif text.startswith("$(", i):
            end = closing(text, i + 2)
            inner.append(text[i + 2:end])
            i, c = end, "" if quoted else "$q"
        elif c == "\\":
            i, c = i + 1, "" if quoted else "q"
        elif c == '"':
            quoted, c = not quoted, "" if quoted else '"q"'
        elif c == "'" and not quoted:
            i, c = max(i, text.find("'", i + 1)), "'q'"
        elif quoted:
            c = ""
        out.append(c)
        i += 1
    return "".join(out), inner


def commands(script):
    """The programs a shell script starts (first words of its commands): enough for the ports' small scripts"""
    text, inner = flatten(re.sub(r"(?m)(^|\s)#.*$", r"\1", script.replace("\\\n", " ")))
    out = set()
    for i in inner:
        out |= commands(i)
    for part in re.split(r"\|\||&&|[;\n|&(){}`]", text):
        words = part.split()
        while words and (words[0] in ("if", "then", "else", "elif", "while", "until", "do", "!", "exec", "command") or re.match(r"\w+=", words[0])):
            words.pop(0)
        if words and re.fullmatch(r"[\w./+-]*[a-zA-Z][\w./+-]*", words[0]) and words[0] not in SHELL and not words[0].endswith(")"):
            out.add(words[0])
    functions = set(re.findall(r"(?m)^\s*([\w-]+)\s*\(\)", script))
    return out - functions


def shell_problems(tree, where, script):
    out = []
    for c in sorted(commands(script)):
        if not program(tree, c):
            out.append("%s: runs %s, which is missing" % (where, c))
    return out


def units(tree, ours=lambda unit: True):
    """Programs, files and units that mothershipOS's and the port's units name and that aren't there"""
    out, have = [], unit_files(tree)
    for u, text in sorted(have.items()):
        if not ours(u):
            continue
        for k, v in settings(text):
            if k.startswith("Exec") and v:
                line = v.lstrip("-+!@:")
                prog = line.split()[0]
                if not program(tree, prog):
                    # a unit for something put on the phone later skips itself without it
                    if ("ConditionPathExists", prog) in settings(text):
                        continue
                    out.append("%s: %s starts %s, which is missing" % (u, k, prog))
                    continue
                m = re.match(r"\S*/(?:ba)?sh -c (['\"])(.*)\1$", line)
                if m:
                    out += shell_problems(tree, u, m[2])
            elif k == "User" and not re.search(r"(?m)^%s:" % re.escape(v), tree.read("/etc/passwd") or ""):
                out.append("%s: runs as the user %s, who doesn't exist" % (u, v))
            elif k in ("Requires", "Wants", "BindsTo", "Requisite"):
                for w in v.split():
                    if w not in have and not w.endswith((".mount", ".device", ".slice")) and "@" not in w and not tree_unit(tree, w):
                        out.append("%s: %s=%s, a unit that doesn't exist" % (u, k, w))
            elif k == "RequiresMountsFor":
                for w in v.split():
                    if not tree.exists(w):
                        out.append("%s: needs the folder %s, which the images don't have" % (u, w))
    return out


def tree_unit(tree, name):
    return any(tree.exists(d + "/" + name) for d in UNITS)


def scripts(tree, top):
    out = []
    for p, h in tree.files(top):
        if os.path.islink(h):
            continue
        with open(h, "rb") as f:
            head = f.read(120).split(b"\n")[0].decode(errors="replace")
        if head.startswith("#!"):
            interp = head[2:].split()[0]
            if not tree.exists(interp):
                out.append("%s: its interpreter %s is missing" % (p, interp))
            elif os.path.basename(interp) in ("sh", "bash"):
                out += shell_problems(tree, p, tree.read(p))
    return out


# ---------------------------------------------------------------- the kernel, its modules and the device tree

class Modules:
    """lib/modules/<release> of the initramfs, by what depmod and the kernel build wrote"""

    def __init__(self, root):
        base = root + "/lib/modules"
        self.dir = base + "/" + os.listdir(base)[0]

        def lines(n):
            with open(self.dir + "/" + n, errors="replace") as f:
                return f.read().splitlines()
        name = lambda p: re.sub(r"\.ko(\..*)?$", "", os.path.basename(p)).replace("-", "_")
        self.files = {name(l.split(":")[0]) for l in lines("modules.dep") if l}
        if not self.files and any(re.search(r"\.ko(\.\w+)?$", n) for _, _, ns in os.walk(self.dir) for n in ns):
            raise ValueError("%s/modules.dep is empty though there are modules: depmod could not read them (is kmod-native built with "
                             "their compression?); the phone would load none" % self.dir)
        self.builtin = {name(l) for l in lines("modules.builtin") if l}
        self.alias, self.info = [], {}
        for l in lines("modules.alias"):
            w = l.split()
            if len(w) == 3 and w[0] == "alias":
                self.alias.append((w[1], w[2].replace("-", "_")))
        with open(self.dir + "/modules.builtin.modinfo", "rb") as f:
            for e in f.read().split(b"\0"):
                m = re.match(rb"([^.=]+)\.([^=]+)=(.*)", e, re.S)
                if m:
                    self.info.setdefault(m[1].decode().replace("-", "_"), []).append((m[2].decode(), m[3].decode(errors="replace")))
                    if m[2] == b"alias":
                        self.alias.append((m[3].decode(errors="replace"), m[1].decode().replace("-", "_")))

    def has(self, module):
        m = module.replace("-", "_")
        return m in self.files or m in self.builtin or any(a == module or a.replace("-", "_") == m for a, _ in self.alias)

    def for_compatible(self, compatible):
        want = "of:NxTxC" + compatible
        return [m for a, m in self.alias if a.startswith("of:") and (fnmatch.fnmatchcase(want, re.sub(r"^of:N[^T]*T[^C]*C", "of:NxTxC", a)))]


def module_names(tree, modules):
    """Modules the images load or blacklist by name and the kernel doesn't have"""
    out = []
    for d in ("/etc/modules-load.d", "/usr/lib/modules-load.d"):
        for p, _ in tree.files(d):
            for l in (tree.read(p) or "").splitlines():
                l = l.strip()
                if l and l[0] not in "#;" and not modules.has(l):
                    out.append("%s: loads %s, which this kernel doesn't have" % (p, l))
    for p, h in tree.files("/usr/local/lib/mothership"):
        text = tree.read(p) if not os.path.islink(h) else None
        if not text or not text.startswith("#!"):
            continue
        text = re.sub(r"(?m)(^|\s)#.*$", "", text)
        lists = re.findall(r"for (\w+) in ([^;\n]+); do modprobe \$\1\b", text)
        names = [n for _, l in lists for n in l.split()] + re.findall(r"modprobe(?:\s+-\w+)*\s+([a-z]\w+)", text)
        out += ["%s: loads %s, which this kernel doesn't have" % (p, n) for n in names if not modules.has(n)]
    return out


def fdt(blob):
    """[(path, {property: bytes})] of a flattened device tree"""
    magic, _, at, strs = struct.unpack_from(">4I", blob, 0)
    assert magic == 0xD00DFEED, "not a device tree"
    out, path, open_nodes = [], [], []
    while True:
        t, = struct.unpack_from(">I", blob, at)
        at += 4
        if t == 1:
            end = blob.index(b"\0", at)
            path.append(blob[at:end].decode())
            open_nodes.append({})
            out.append(("/".join(path) or "/", open_nodes[-1]))
            at = (end + 4) & ~3
        elif t == 2:
            path.pop()
            open_nodes.pop()
        elif t == 3:
            n, name = struct.unpack_from(">2I", blob, at)
            open_nodes[-1][blob[strs + name:blob.index(b"\0", strs + name)].decode()] = blob[at + 8:at + 8 + n]
            at = (at + 8 + n + 3) & ~3
        elif t == 9:
            return out


def strings(v):
    return [s.decode(errors="replace") for s in v.split(b"\0") if s]


def enabled(nodes):
    """The device tree's nodes that are on (none of their parents disabled)"""
    off, out = [], []
    for p, props in nodes:
        if any(p.startswith(o + "/") for o in off):
            continue
        if strings(props.get("status", b"okay\0"))[:1] not in (["okay"], ["ok"]):
            off.append(p)
            continue
        out.append((p, props))
    return out


def core_list(text, config):
    """dt-core.txt: `compatible [CONFIG_X]` a line. An entry that names an option counts only while this kernel has it"""
    out = []
    for line in text.splitlines():
        words = line.split("#")[0].split()
        if words and all(re.search(r"^%s=[ym]$" % w, config, re.M) for w in words[1:]):
            out.append(words[0])
    return out


def device_tree(nodes, modules, driven_by_core, known):
    """Enabled devices no driver of this kernel takes. driven_by_core: compatibles the kernel handles without a driver;
    known: {compatible: why it has none}, the port's own list. Returns (problems, entries of `known` that aren't needed)"""
    out, used = [], set()
    for p, props in enabled(nodes):
        c = strings(props.get("compatible", b""))
        if not c or p.count("/") < 1 or p == "/":
            continue
        if any(modules.for_compatible(x) for x in c) or any(fnmatch.fnmatchcase(x, k) for x in c for k in driven_by_core):
            continue
        why = [k for k in known if any(fnmatch.fnmatchcase(x, k) for x in c)]
        if why:
            used.update(why)
        else:
            out.append("%s (%s): enabled in the device tree, and no driver in this kernel takes it" % (p, c[0]))
    return out, sorted(set(known) - used)


def lost_parts(name, *trees):
    """The .bNN files a split image (.mdt: its ELF headers only) lists and that aren't there"""
    for t in trees:
        for d in ("/usr/lib/firmware/", "/lib/firmware/"):
            h = t.host(d + name[:-4] + ".mdt")
            if not h:
                continue
            with open(h, "rb") as f:
                b = f.read()
            if b[:4] != b"\x7fELF":
                return []
            wide = b[4] == 2
            phoff, = struct.unpack_from("<Q" if wide else "<I", b, 32 if wide else 28)
            size, count = struct.unpack_from("<HH", b, 54 if wide else 42)
            filesz = [struct.unpack_from("<Q" if wide else "<I", b, phoff + i * size + (32 if wide else 16))[0] for i in range(count)]
            parts = ["%s.b%02d" % (name[:-4], i) for i, n in enumerate(filesz) if n]
            return [p for p in parts if not t.exists(d + p)]
    return []


def stock_firmware(tree):
    """Firmware a service takes from the phone's own partitions at boot, by its port's answers (/etc/mothership/*.json
    `firmware`: {name: {partition, file}}), as far as a unit of the images really runs that step"""
    out = set()
    for p, _ in tree.files("/etc/mothership"):
        if p.endswith(".json"):
            c = json.loads(tree.read(p))
            step = r"(?m)^Exec\w+=\S*/mship-%s firmware$" % re.escape(os.path.basename(p)[:-5])
            if isinstance(c, dict) and isinstance(c.get("firmware"), dict) and any(re.search(step, t) for t in unit_files(tree).values()):
                out |= set(c["firmware"])
    return out


def firmware(nodes, tree, initramfs, known):
    """Firmware the device tree names for enabled devices and neither the root, the initramfs nor the phone's own partitions have"""
    out, used, stock = [], set(), stock_firmware(tree)
    for p, props in enabled(nodes):
        # firmware-name, and a driver's own properties that name a file
        names = {s for k, v in props.items() if v.endswith(b"\0") for s in strings(v)
                 if k == "firmware-name" or re.fullmatch(r"[\w./+-]+/[\w.+-]+\.(bin|mbn|mdt|elf|fw|jsn|tlv)", s)}
        for f in sorted(names):
            if f in known:
                used.add(f)
                continue
            if f in stock:
                continue
            names = [f] + ([f[:-4] + ".mdt"] if f.endswith(".mbn") else [])
            # Qualcomm's Bluetooth driver puts qca/ before the name (btqca.c)
            if any(c.endswith("-bt") for c in strings(props.get("compatible", b""))):
                names.append("qca/" + f)
            if not any(t.exists(d + "/" + n + z) for t in (tree, initramfs) for n in names for z in ("", ".zst", ".xz")
                       for d in ("/usr/lib/firmware", "/lib/firmware", "/usr/lib/firmware/updates", "/lib/firmware/updates")):
                out.append("%s: wants the firmware %s, which is missing" % (p, f))
            elif f.endswith((".mdt", ".mbn")):
                out += ["%s: firmware %s: its part %s is missing" % (p, f, x) for x in lost_parts(f, tree, initramfs)]
    return out, sorted(set(known) - used)


def firmware_kept(tree, initramfs):
    """Firmware only the initramfs has: gone once the phone's root is mounted, and a driver may read it later (the GPU's at
    its first use) or again (after a crash)"""
    def names(t):
        return {re.sub(r"\.(zst|xz)$", "", p[len(d):]) for d in ("/usr/lib/firmware/", "/lib/firmware/") for p, _ in t.files(d[:-1])}
    return ["%s: the initramfs has this firmware, the images don't" % f for f in sorted(names(initramfs) - names(tree))]


# ---------------------------------------------------------------- the phone's layout (host-layout.json)

def port_layout(system, port, layout):
    """What a port may not do, or phones differ where a VM can see it: files of its own in their places and nothing else, no
    file or unit of the system replaced, a shared service only ordered. system, port: Trees"""
    out, shared = [], {os.path.basename(p) for d in UNITS for p, _ in system.files(d) if p.count("/") == d.count("/") + 1}
    for p, h in sorted(port.files()):
        name = p[len(UNITS[0]) + 1:] if p.startswith(UNITS[0] + "/") else ""
        unit = name.split("/")[0][:-2]
        if p == "/etc/fstab":
            out.append("%s: mship-init mounts the phone's partition, the same way on every phone" % p)
        elif system.exists(p) or name in shared:
            out.append("%s: replaces a file of the system" % p)
        elif not any(fnmatch.fnmatchcase(p, g) for g in layout["port_files"]):
            out.append("%s: no place for a port's file (host-layout.json port_files)" % p)
        elif any(fnmatch.fnmatchcase(p, g) for g in layout["phone_files"]):
            out.append("%s: a setting of the phone's owner, not the port's" % p)
        elif unit in shared and name.endswith(".conf"):
            with open(h) as f:
                text = re.sub(r"\\\n\s*", " ", f.read())
            for line in text.splitlines():
                key = line.split("=")[0].strip()
                if line.strip() and line[0] not in "#;[" and not any(fnmatch.fnmatchcase(key, g) for g in layout["port_drop_ins"]):
                    out.append("%s: %s changes what a shared service does; a port may only say when it starts" % (p, key))
    return out


def same_system(record, sources, machine, sha256):
    """The system image is one file for every phone. record: a file of the build directory, {"sources", "images": {machine:
    sha256}}. Returns the phones whose image, made of the same sources, is another one"""
    old = {}
    if os.path.exists(record):
        with open(record) as f:
            old = json.load(f)
    images = dict(old["images"] if old.get("sources") == sources else {}, **{machine: sha256})
    with open(record, "w") as f:
        json.dump({"sources": sources, "images": images}, f)
    return sorted(m for m, s in images.items() if s != sha256)


# ---------------------------------------------------------------- the cameras' tuning

TUNING, IPA = "/usr/share/libcamera/ipa/simple", "/usr/lib/libcamera/ipa/ipa_soft_simple.so"


def camera_plugins(tree):
    """The GStreamer plugins of mship-camera's pipeline: libcamerasrc, v4l2sink, the caps filter"""
    return ["%s: missing, mship-camera's pipeline needs it" % p for p in ("/usr/lib/gstreamer-1.0/libgst%s.so" % n for n in ("libcamera", "video4linux2", "coreelements"))
            if not tree.exists(p)]


def camera_tuning(tree):
    """The algorithms libcamera's tuning files name are in the libcamera that was built: with one it doesn't know, it gives
    up on its software ISP and the camera has no picture. What it has: the names in the types of its algorithm factories."""
    files = [p for p, _ in tree.files(TUNING) if p.endswith(".yaml")]
    if not files:
        return []
    host = tree.host(IPA)
    if not host:
        return ["%s: missing, and there are tuning files for it" % IPA]
    with open(host, "rb") as f:
        have = {n[:int(k)].decode() for k, n in re.findall(rb"10algorithms(\d+)(\w+?)EEE", f.read())}
    out = []
    for p in files:
        text = re.sub(r"#.*", "", tree.read(p))
        items = re.findall(r"^( *)- *(\w+) *:", text.partition("\nalgorithms:")[2], re.M)
        if not items:
            out.append("%s: names no algorithms" % p)
        out += ["%s: this libcamera has no algorithm %s (it has %s)" % (p, n, ", ".join(sorted(have)))
                for i, n in items if i == items[0][0] and n not in have]
    return out


# ---------------------------------------------------------------- the port's answers

HARDWARE = ("audio", "headset", "video", "battery", "usb", "display-ext", "wifi", "bluetooth", "cellular", "location", "cameras", "sensors", "fingerprint", "nfc", "alarm", "vibrator")
DEVICE_KEYS = {"_doc", "panel", "home_key", "backlight", "data", "dp_audio", "modem", "hardware", "video", "wake"}
PANEL_KEYS = {"refresh_hz": int, "dpi": int, "scale": (int, float), "top_inset": int}


def port_answers(tree, by_handles=()):
    """device.json and the device services' files: everything answered, nothing misspelt.
    by_handles: the hardware keys the handle check answers for (handles.py)"""
    out, base = [], "/etc/mothership/"
    for p, h in tree.files("/etc/mothership"):
        if p.endswith(".json"):
            try:
                json.loads(tree.read(p))
            except ValueError as e:
                out.append("%s: not JSON (%s)" % (p, e))
    if out:
        return out
    text = tree.read(base + "device.json")
    if text is None:
        return [base + "device.json: missing"]
    c = json.loads(text)
    out += ["device.json: unknown key %s" % k for k in c if k not in DEVICE_KEYS]
    panel = c.get("panel", {})
    out += ["device.json: panel.%s isn't said" % k for k in PANEL_KEYS if k not in panel]
    out += ["device.json: unknown key panel.%s" % k for k in panel if k not in PANEL_KEYS]
    out += ["device.json: panel.%s: %r isn't a number" % (k, panel[k]) for k, t in PANEL_KEYS.items() if k in panel and not isinstance(panel[k], t)]
    if "home_key" not in c:
        out.append("device.json: home_key isn't said (0: the phone has no spare key)")
    out += ["device.json: data.%s: a path on the data partition, and in words what it is" % k for k, v in c.get("data", {}).items()
            if k.startswith(("/", "mship-images")) or ".." in k or not isinstance(v, str) or not v.strip()]
    hw = c.get("hardware", {})
    out += ["device.json: unknown hardware %s" % k for k in hw if k not in HARDWARE]
    for k in HARDWARE:
        if k in by_handles:
            continue
        if k not in hw:
            out.append("device.json: hardware.%s isn't said: true, or in words why not" % k)
        elif hw[k] is False or (isinstance(hw[k], str) and not hw[k].strip()):
            out.append("device.json: hardware.%s: say in words why not" % k)
    return out
