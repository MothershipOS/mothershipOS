"""What the phone's own screen is made of, checked before it is on a phone: the session's sway configuration, the shell's
icons and the letters it writes. Each function returns the problems it found. Trees: tree.py"""
import os
import re
import struct
import subprocess
import tempfile

from .tree import program, settings, unit_files

DEVICE_CONF = "/run/mothership/sway/device.conf"


def session(tree, device_conf, sway=None):
    """mship-sway.service's sway: one configuration, named on its command line, that this sway accepts and that names nothing
    the images don't have. device_conf: an example of what mship-system writes on the phone; sway: runs the images' sway on a
    configuration (run_sway), None: don't"""
    start = [v for k, v in settings(unit_files(tree).get("mship-sway.service", "")) if k == "ExecStart" and v]
    m = re.search(r"\s(?:-c|--config)[ =](/\S+)", start[-1]) if start else None
    if not m:
        return ["mship-sway.service: sway isn't told its configuration (-c): it would take sway's own or one in a home folder"]
    path, text = m[1], tree.read(m[1])
    if text is None:
        return ["mship-sway.service: the configuration %s is missing" % path]
    out, say = [], lambda n, what: out.append("%s line %d: %s" % (path, n, what))
    if not re.search(r"(?m)^\s*swaynag_command\s+-\s*$", text):
        out.append("%s: no `swaynag_command -`: sway would put its error bar on the phone's screen" % path)
    whole = []
    for n, line in enumerate(text.splitlines(), 1):
        words = line.split()
        if words[:1] == ["include"]:
            if words[1:] != [DEVICE_CONF]:
                say(n, "includes %s: everything is in this file, only the phone's part (%s) is not" % (" ".join(words[1:]), DEVICE_CONF))
            else:
                whole += device_conf.splitlines()
            continue
        whole.append(line)
    for n, line in enumerate(text.splitlines() + device_conf.splitlines(), 1):
        line = line.split("#")[0] if line.lstrip().startswith("#") else line
        words = line.replace('"', " ").replace("'", " ").split()
        if not words or words[0] == "include":
            continue
        for i, w in enumerate(words):
            if w in ("exec", "exec_always"):
                w = next((x for x in words[i + 1:] if not x.startswith("--")), "")
                if not program(tree, w):
                    say(n, "starts %s, which is missing" % w)
            elif w in ("bg", "background") and words[0] == "output" and not program(tree, "swaybg"):
                say(n, "a background, and swaybg is missing")
            elif w.startswith("/") and not tree.exists(w) and words[max(i - 1, 0)] not in ("exec", "exec_always"):
                say(n, "names %s, which is missing" % w)
    return out + (["%s: sway: %s" % (path, e) for e in sway("\n".join(whole) + "\n")] if sway else [])


def run_sway(root, qemu=("qemu-aarch64",)):
    """The images' own sway (root: the system's files), only reading a configuration (sway -C)"""
    def run(text):
        with tempfile.TemporaryDirectory() as t:
            with open(t + "/config", "w") as f:
                f.write(text)
            env = {"PATH": os.environ.get("PATH", ""), "XDG_RUNTIME_DIR": t, "HOME": t, "WLR_BACKENDS": "headless", "WLR_RENDERER": "pixman",
                   # the images' keyboard layouts, never the build machine's
                   "XKB_CONFIG_ROOT": root + "/usr/share/X11/xkb"}
            r = subprocess.run([*qemu, "-L", root, root + "/usr/bin/sway", "-C", "-c", t + "/config"], env=env, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace", timeout=300)
        # it says yes to a configuration with an error in a file it includes: what it writes counts too
        bad = [re.sub(r" \(/\S*\)$", "", e) for e in re.findall(r"Error on line \d+ (.*)", r.stdout)]
        return bad or (["did not accept it: " + " / ".join(r.stdout.splitlines()[-3:])] if r.returncode or "loading config" in r.stdout else [])
    return run


# ---------------------------------------------------------------- icons

TOOLKIT = ("/usr/lib/libgtk-4.so.1", "/usr/lib/libadwaita-1.so.0")
# words that only look like icons (properties, style classes), and icons of widgets the shell doesn't have
NOT_SHOWN = {"sv-symbolic", "is-symbolic", "use-symbolic", "force-symbolic", "icon-redraw-symbolic", "traditional-symbolic", "emblem-documents-symbolic"}


def icons(tree):
    """Icons GTK's and libadwaita's widgets show by name and neither they nor the shell has compiled in. What the sources name
    themselves stops the shell's own build (crates/mship-shell/build.rs)"""
    blobs = []
    for p in TOOLKIT + ("/usr/local/bin/mship-shell",):
        h = tree.host(p)
        if not h:
            return ["%s: missing" % p]
        with open(h, "rb") as f:
            blobs.append(f.read())
    named = {n.decode() for b in blobs[:2] for n in re.findall(rb"(?<![\w-])[a-z][a-z0-9-]*-symbolic(?![\w.-])", b)} - NOT_SHOWN
    return ["%s: a widget's icon that is neither in GTK nor in crates/mship-shell/icons" % n for n in sorted(named)
            if not any(n.encode() + b".svg" in b for b in blobs)]


# ---------------------------------------------------------------- letters

def letters(font):
    """The characters a TrueType/OpenType font (its bytes) has: its cmap tables of format 4 and 12"""
    have = set()
    count, = struct.unpack_from(">H", font, 4)
    at = next((struct.unpack_from(">I", font, 12 + i * 16 + 8)[0] for i in range(count) if font[12 + i * 16:16 + i * 16] == b"cmap"), None)
    if at is None:
        return have
    for i in range(struct.unpack_from(">H", font, at + 2)[0]):
        t = at + struct.unpack_from(">I", font, at + 4 + i * 8 + 4)[0]
        kind, = struct.unpack_from(">H", font, t)
        if kind == 4:
            n, = struct.unpack_from(">H", font, t + 6)
            row = lambda k, sign="H": struct.unpack_from(">%d%s" % (n // 2, sign), font, t + 14 + k * n + (2 if k else 0))
            for k, (end, start, delta, off) in enumerate(zip(row(0), row(1), row(2), row(3))):
                for c in range(start, min(end, 0xFFFE) + 1):
                    g = c + delta if not off else struct.unpack_from(">H", font, t + 16 + 3 * n + 2 * k + off + 2 * (c - start))[0]
                    if g & 0xFFFF:
                        have.add(c)
        elif kind == 12:
            for k in range(struct.unpack_from(">I", font, t + 12)[0]):
                start, end, g = struct.unpack_from(">3I", font, t + 16 + 12 * k)
                have.update(range(start + (not g), end + 1))
    return have


# crates whose text is never on the phone's screen
NOT_ON_SCREEN = ("mship-dev", "mship-handle-test", "mship-testguest")


def glyphs(tree, crates):
    """Characters in the sources' texts that no font of the images has: the screen would show boxes"""
    have = set()
    for p, h in tree.files("/usr/share/fonts"):
        if p.endswith((".ttf", ".otf")) and os.path.isfile(h):
            with open(h, "rb") as f:
                have |= letters(f.read())
    out = {}
    for d, _, names in os.walk(crates):
        rel = os.path.relpath(d, crates).split(os.sep)
        if rel[0] in NOT_ON_SCREEN or rel[1:2] != ["src"]:
            continue
        for n in names:
            if n.endswith(".rs"):
                with open(os.path.join(d, n)) as f:
                    text = re.sub(r"(?m)(^|\s)//.*$", "", f.read())
                for c in set(text):
                    # U+FE0E/F only choose a style
                    if ord(c) > 126 and ord(c) not in have and ord(c) not in (0xFE0E, 0xFE0F):
                        out.setdefault(c, set()).add(os.path.relpath(os.path.join(d, n), crates))
    return ["%s (U+%04X, %s): in no font of the images" % (c, ord(c), ", ".join(sorted(f))) for c, f in sorted(out.items())]
