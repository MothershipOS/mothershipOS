"""The boot image's parts: the initramfs archive and the Android boot image."""
import gzip
import hashlib
import os
import stat
import struct
import subprocess
import tempfile

try:
    import bb
except ImportError:     # the tests, outside BitBake
    bb = None


def cpio(root, extra=()):
    """A newc archive of a directory, owned by root, without times; extra: [(name, mode, (major, minor))] device nodes"""
    out, ino = bytearray(), 0

    def add(name, mode, data=b"", rdev=(0, 0)):
        nonlocal ino
        ino += 1
        n = name.encode() + b"\0"
        f = [ino, mode, 0, 0, 1, 0, len(data), 0, 0, *rdev, len(n), 0]
        out.extend(b"070701" + b"".join(b"%08x" % v for v in f) + n)
        out.extend(bytes(-len(out) % 4))
        out.extend(data)
        out.extend(bytes(-len(out) % 4))

    names = []
    for d, dirs, files in os.walk(root):
        names += [os.path.relpath(os.path.join(d, x), root) for x in dirs + files]
    for n in sorted(names):
        p = os.path.join(root, n)
        st = os.lstat(p)
        if stat.S_ISLNK(st.st_mode):
            add(n, 0o120777, os.readlink(p).encode())
        elif stat.S_ISDIR(st.st_mode):
            add(n, 0o040755)
        else:
            with open(p, "rb") as f:
                add(n, 0o100755 if st.st_mode & 0o111 else 0o100644, f.read())
    for name, mode, rdev in extra:
        add(name, mode, rdev=rdev)
    ino = -1
    add("TRAILER!!!", 0)
    out.extend(bytes(-len(out) % 512))
    return bytes(out)


def android_v0(kernel, ramdisk, boot):
    """An Android boot image, header version 0 (boot: port.json's boot)"""
    num = lambda k: int(str(boot[k]), 0)
    page, base = num("page_size"), num("base")
    pad = lambda b: b + bytes(-len(b) % page)
    cmdline = boot["cmdline"].encode()
    assert len(cmdline) < 512, "boot.cmdline: over 511 bytes"
    h = hashlib.sha1()
    for part in (kernel, ramdisk, b""):
        h.update(part)
        h.update(struct.pack("<I", len(part)))
    head = b"ANDROID!" + struct.pack(
        "<10I", len(kernel), base + num("kernel_offset"), len(ramdisk), base + num("ramdisk_offset"), 0, base + 0x00F00000,
        base + num("tags_offset"), page, 0, 0)
    head += bytes(16) + cmdline.ljust(512, b"\0") + h.digest().ljust(32, b"\0") + bytes(1024)
    return pad(head) + pad(kernel) + pad(ramdisk)


# ---------------------------------------------------------------- el2 two-image nesting
# A device with port.json boot.el2 ships ONE flashable image: a stage-1 Android boot image (a Linux
# bring-up kernel that prepares the SoC at EL1 and takes EL2) whose ramdisk carries the stage-2
# mothershipOS kernel, device tree, initramfs and an autolaunch binary as four placeholder entries.
# This is the proven, hand-rolled flow of polaris-el2-clean/polaris-root/build-image.sh, ported to
# pure functions so it is unit-testable; dtc/fdtput stay isolated in dtb_payload_edits().


def parse_android_boot(data):
    """Pick a header-version-0 Android boot image apart: its kernel and (still compressed) ramdisk,
    its cmdline, page size and the load addresses, so a nested image can keep them verbatim."""
    if data[:8] != b"ANDROID!":
        raise ValueError("not an Android boot image")
    ksize, kaddr, rsize, raddr, _ssize, _saddr, taddr, page = struct.unpack_from("<8I", data, 8)
    up = lambda n: (n + page - 1) // page * page
    kernel = data[page:page + ksize]
    roff = page + up(ksize)
    ramdisk = data[roff:roff + rsize]
    cmdline = data[64:64 + 512].split(b"\0", 1)[0].decode()
    return {"kernel": kernel, "ramdisk": ramdisk, "cmdline": cmdline,
            "page_size": page, "kernel_addr": kaddr, "ramdisk_addr": raddr, "tags_addr": taddr}


def _cpio_records(raw):
    """Walk a newc (070701) archive, yielding [header-fields], name-bytes, data-bytes, key for each
    record up to and including TRAILER!!!. key is the name without a NUL or a leading ./"""
    pos = 0
    while True:
        if raw[pos:pos + 6] != b"070701":
            raise ValueError("not a newc cpio archive")
        h = [int(raw[pos + 6 + i * 8:pos + 14 + i * 8], 16) for i in range(13)]
        name = raw[pos + 110:pos + 110 + h[11]]
        at = pos + 110 + h[11] + (-(110 + h[11]) % 4)
        data = raw[at:at + h[6]]
        pos = at + h[6] + (-h[6] % 4)
        key = name.rstrip(b"\0").decode().removeprefix("./")
        yield h, name, data, key
        if key == "TRAILER!!!":
            return


def cpio_entries(raw):
    """{name: data} of an uncompressed newc archive, for inspection and tests"""
    return {key: data for h, name, data, key in _cpio_records(raw) if key != "TRAILER!!!"}


def cpio_replace(raw, replacements):
    """Rewrite an uncompressed newc archive, swapping the data of each named entry. Raises if any
    name is absent, so a stale placeholder can never ship empty."""
    todo = dict(replacements)
    out = bytearray()
    p4 = lambda n: b"\0" * (-n % 4)
    for h, name, data, key in _cpio_records(raw):
        if key in todo:
            data = todo.pop(key)
            h[6] = len(data)
        out += b"070701" + b"".join(b"%08x" % v for v in h) + name + p4(110 + len(name)) + data + p4(len(data))
    if todo:
        raise ValueError("cpio: entries not found: %s" % ", ".join(sorted(todo)))
    return bytes(out)


def _num(v):
    return v if isinstance(v, int) else int(str(v), 0)


def _decompress(data):
    """Inflate a gzip or zstd ramdisk (zstd via the tool, so no third-party module is needed)."""
    if data[:2] == b"\x1f\x8b":
        return gzip.decompress(data)
    if data[:4] == b"\x28\xb5\x2f\xfd":
        return subprocess.run(["zstd", "-dqc"], input=data, stdout=subprocess.PIPE, check=True).stdout
    raise ValueError("ramdisk: unrecognised compression (not gzip or zstd)")


def _zstd19(raw):
    return subprocess.run(["zstd", "-q", "-19", "-T6", "-c"], input=raw, stdout=subprocess.PIPE, check=True).stdout


def el2_contract(top):
    """mothershipOS's EL2 hand-over contract (el2-contract.json at the repo root): the entry point
    every el2 stage follows. `top` is MOTHERSHIP_DIR. The build reads load.initrd_base from here so the
    hand-over addresses live in one place; see docs/el2-contract.md."""
    import json
    with open(os.path.join(top, "el2-contract.json")) as f:
        return json.load(f)


def arm64_image_size(image):
    """The arm64 Image's effective in-memory size (the u64 at offset 16, which includes BSS), or 0 if the
    kernel left it unset. Raises if `image` is not an arm64 Image (magic 0x644d5241 at 0x38)."""
    if len(image) < 64 or struct.unpack_from("<I", image, 0x38)[0] != 0x644D5241:
        raise ValueError("not an arm64 Image (bad magic at 0x38)")
    return struct.unpack_from("<Q", image, 16)[0]


def dtb_payload_edits(dtb, payload_base, payload_size, reserved, initrd_len, fdtput="fdtput"):
    """Return the stage-2 board dtb with the carve-outs a nested boot needs: a mappable
    /reserved-memory window for the payload at payload_base (size payload_size), a no-map
    /reserved-memory/<name>@<addr> for every `reserved` entry ({name, addr, size}), and
    /chosen linux,initrd-{start,end} spanning the initrd in that window. fdtput is kept here so the
    cpio/boot-image rewrite above stays pure. Addresses/sizes may be ints or 0x strings."""
    base, size = _num(payload_base), _num(payload_size)
    fd, path = tempfile.mkstemp(suffix=".dtb")
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(dtb)
        # -p auto-creates the node path, so this works whether or not the dtb already has /reserved-memory
        put = lambda *args: subprocess.check_call([fdtput, "-p", path, *args])
        # a /reserved-memory created by -p would lack these; set them so reg (2 address + 2 size cells) parses.
        # Harmless to re-set on a board dtb that already has /reserved-memory (same values).
        put("-t", "x", "/reserved-memory", "#address-cells", "2")
        put("-t", "x", "/reserved-memory", "#size-cells", "2")
        put("/reserved-memory", "ranges")                 # empty: child reg is in the root address space
        window = "/reserved-memory/memory@%x" % base      # mappable: the initrd lives here
        put("-t", "x", window, "reg", "0", "%x" % base, "0", "%x" % size)
        for r in reserved:                                 # locked regions the kernel must not map
            a, s = _num(r["addr"]), _num(r["size"])
            node = "/reserved-memory/%s@%x" % (r["name"], a)
            put("-t", "x", node, "reg", "0", "%x" % a, "0", "%x" % s)
            put(node, "no-map")
        put("-t", "x", "/chosen", "linux,initrd-start", "%x" % base)
        put("-t", "x", "/chosen", "linux,initrd-end", "%x" % (base + initrd_len))
        with open(path, "rb") as f:
            return f.read()
    finally:
        os.unlink(path)


def nest(stage1, image, initrd, dtb, autolaunch, compress=None):
    """Nest a stage-2 payload inside a stage-1 Android boot image and return the combined image.
    stage1: the stage-1 Android boot image (bytes). image/initrd/dtb/autolaunch: the stage-2 payload
    bytes for the ramdisk's payload/Image, payload/initrd, payload/dtb and bin/autolaunch entries
    (dtb should already carry dtb_payload_edits). The stage-1 kernel, cmdline and load addresses are
    kept verbatim via android_v0. compress(raw)->bytes re-compresses the ramdisk; default zstd -19."""
    if compress is None:
        compress = _zstd19
    s1 = parse_android_boot(stage1)
    ramdisk = cpio_replace(_decompress(s1["ramdisk"]), {
        "payload/Image": image, "payload/initrd": initrd, "payload/dtb": dtb, "bin/autolaunch": autolaunch})
    boot = {"page_size": s1["page_size"], "base": 0, "kernel_offset": s1["kernel_addr"],
            "ramdisk_offset": s1["ramdisk_addr"], "tags_offset": s1["tags_addr"], "cmdline": s1["cmdline"]}
    return android_v0(s1["kernel"], compress(ramdisk), boot)


def check_size(path, limit):
    size = os.path.getsize(path)
    if size > limit:
        bb.fatal("%s: %d bytes, over the boot partition's %d (port.json boot.max_size)" % (os.path.basename(path), size, limit))
    bb.note("%s: %d of %d bytes" % (path, size, limit))
