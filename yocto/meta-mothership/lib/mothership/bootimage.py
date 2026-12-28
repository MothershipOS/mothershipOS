"""The boot image's parts: the initramfs archive and the Android boot image."""
import hashlib
import os
import stat
import struct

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


def check_size(path, limit):
    size = os.path.getsize(path)
    if size > limit:
        bb.fatal("%s: %d bytes, over the boot partition's %d (port.json boot.max_size)" % (os.path.basename(path), size, limit))
    bb.note("%s: %d of %d bytes" % (path, size, limit))
