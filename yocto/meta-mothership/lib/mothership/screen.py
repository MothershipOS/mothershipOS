"""What the phone's own screen is made of, checked before it is on a phone: the programs that have it start with the phone,
no compositor is left beside them, the shell's icons and the letters it writes. Each function returns the problems it
found. Trees: tree.py"""
import os
import re
import struct

# the one that has the displays, and the home screen
SERVICES = ("mship-screen.service", "mship-home.service")
# a compositor, what came with it and its libraries: nothing of the images starts them, and one beside mship-screen would
# take the displays from it
NOT_HERE = re.compile(r"(?:(?:mship-)?sway(?:-mship|bg|idle|msg|nag|bar|lock)?|wvkbd(?:-\w+)?|foot(?:client)?|grim|seatd(?:-launch)?)"
                      r"(?:\.service|\.socket)?|lib(?:wlroots|seat)\b.*")


def session(tree):
    """mship-screen and mship-home are enabled (that their programs are there: tree.units), and nothing of NOT_HERE is"""
    files = [p for p, _ in tree.files()]
    enabled = {os.path.basename(p) for p in files if os.path.dirname(p).endswith(".wants")}
    out = ["%s: not enabled, the phone's screen would stay empty" % u for u in SERVICES if u not in enabled]
    where = re.compile(r"/s?bin$|/lib(/|$)|/systemd/system(/|$)")
    return out + sorted("%s: belongs to the compositor the images don't have" % p for p in files
                        if where.search(os.path.dirname(p)) and NOT_HERE.fullmatch(os.path.basename(p)))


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


# crates whose text no font of the images draws: never on the phone's screen, or drawn with their own letters (mship-liquid)
NOT_ON_SCREEN = ("mship-dev", "mship-handle-test", "mship-testguest", "mship-home", "mship-liquid", "mship-screen")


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
