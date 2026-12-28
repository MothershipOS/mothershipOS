"""The host kernel's configuration and boot logo."""
import re


def entries(text):
    """[(symbol, value or None for "is not set")] of a .config or fragment"""
    out = []
    for l in text.splitlines():
        m = re.fullmatch(r"(CONFIG_\w+)=(.*)", l) or re.fullmatch(r"# (CONFIG_\w+) is not set()", l)
        if m:
            out.append((m[1], None if l.startswith("#") else m[2]))
    return out


def line(name, value):
    return "# %s is not set" % name if value is None else "%s=%s" % (name, value)


def merge(config, changes):
    """The .config with every change set: its line replaced, or added at the end"""
    want = dict(changes)
    out = [l for l in config.splitlines() if not ((m := re.search(r"CONFIG_\w+", l)) and m[0] in want and entries(l))]
    return "\n".join(out + [line(k, v) for k, v in want.items()]) + "\n"


def contradictions(common, device):
    """The options the device's fragment sets otherwise than the shared one"""
    shared = dict(entries(common))
    return ["  %s: %s for the device, %s for all" % (n, v or "not set", shared[n] or "not set")
            for n, v in entries(device) if n in shared and shared[n] != v]


def unmet(config, fragment):
    """The fragment's requests the resolved .config doesn't have ("is not set" holds for a symbol that isn't there)"""
    have = dict(entries(config))
    want = dict(entries(fragment))
    return [line(k, v) + "   (is: %s)" % (have.get(k) or "not set") for k, v in want.items() if have.get(k) != v]


def other_platforms(kconfig_platforms):
    """CONFIG_ARCH_* of the SoC families that aren't Qualcomm"""
    return [("CONFIG_ARCH_" + s, None) for s in re.findall(r"^(?:menu)?config ARCH_(\w+)$", kconfig_platforms, re.M) if s != "QCOM"]


def logo_ppm(png):
    """An 8-bit RGB(A) or indexed PNG as the plain PPM the kernel's pnmtologo takes (at most 224 colors)"""
    import struct
    import zlib
    assert png[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    at, idat, plte = 8, b"", b""
    while at < len(png):
        n, kind = struct.unpack(">I4s", png[at:at + 8])
        body = png[at + 8:at + 8 + n]
        at += 12 + n
        if kind == b"IHDR":
            w, h, depth, color, _, _, interlace = struct.unpack(">IIBBBBB", body)
        elif kind == b"PLTE":
            plte = body
        elif kind == b"IDAT":
            idat += body
    assert interlace == 0 and color in (2, 3, 6) and (depth == 8 or color == 3), "boot logo: RGB(A) or indexed PNG, not interlaced"
    bpp = {2: 3, 3: 1, 6: 4}[color]
    raw, stride = zlib.decompress(idat), (w * bpp * depth + 7) // 8
    prev, px = bytearray(stride), []
    for y in range(h):
        f, row = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for i in range(stride):
            a, b = (row[i - bpp] if i >= bpp else 0), prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if f == 4:
                p = a + b - c
                d = (abs(p - a), abs(p - b), abs(p - c))
                add = a if d[0] <= d[1] and d[0] <= d[2] else b if d[1] <= d[2] else c
            else:
                add = (0, a, b, (a + b) // 2)[f]
            row[i] = (row[i] + add) & 255
        prev = row
        if color == 3:
            for x in range(w):
                v = row[x * depth // 8] >> (8 - depth - x * depth % 8) & ((1 << depth) - 1)
                px.append(tuple(plte[v * 3:v * 3 + 3]))
        else:
            px += [tuple(row[x * bpp:x * bpp + 3]) for x in range(w)]
    assert len(set(px)) <= 224, "boot logo: %d colors (the kernel takes 224)" % len(set(px))
    return "P3\n%d %d\n255\n" % (w, h) + "".join("%d %d %d\n" % p for p in px)
