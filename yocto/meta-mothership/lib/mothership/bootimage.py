"""The boot image's parts: the initramfs archive and the Android boot image."""
import hashlib
import json
import os
import stat
import struct
import subprocess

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


def android_v0(kernel, ramdisk, boot, cmdline):
    """An Android boot image, header version 0 (boot: port.json's boot, for the addresses)"""
    num = lambda k: int(str(boot[k]), 0)
    page, base = num("page_size"), num("base")
    pad = lambda b: b + bytes(-len(b) % page)
    cmdline = cmdline.encode()
    assert len(cmdline) < 512, "the boot image's command line: over 511 bytes"
    h = hashlib.sha1()
    for part in (kernel, ramdisk, b""):
        h.update(part)
        h.update(struct.pack("<I", len(part)))
    head = b"ANDROID!" + struct.pack(
        "<10I", len(kernel), base + num("kernel_offset"), len(ramdisk), base + num("ramdisk_offset"), 0, base + 0x00F00000,
        base + num("tags_offset"), page, 0, 0)
    head += bytes(16) + cmdline.ljust(512, b"\0") + h.digest().ljust(32, b"\0") + bytes(1024)
    return pad(head) + pad(kernel) + pad(ramdisk)


def edit_dtb(path, cmdline=None, initrd=None):
    """Put into a board's device tree what no boot loader adds: the kernel's command line; initrd (window, its size,
    the initrd's size): where the initrd is, in memory that is reserved for it"""
    put = lambda *args: subprocess.check_call(["fdtput", "-p", path, *args])
    if cmdline:
        put("-t", "s", "/chosen", "bootargs", cmdline)
    if initrd:
        base, window, size = initrd
        put("-t", "x", "/reserved-memory/memory@%x" % base, "reg", "0", "%x" % base, "0", "%x" % window)
        put("-t", "x", "/chosen", "linux,initrd-start", "%x" % base)
        put("-t", "x", "/chosen", "linux,initrd-end", "%x" % (base + size))


# ---------------------------------------------------------------- the EL2 target
# One Android boot image with two kernels: stage 1 comes up at EL1, prepares the SoC, takes EL2 (el2/<soc>-EL2) and
# starts stage 2, mothershipOS's own kernel, from payload/ in its ramdisk (docs/el2-contract.md).


def el2_layout(top):
    """Where stage 2 is loaded: el2-contract.json's addresses as numbers"""
    with open(os.path.join(top, "el2-contract.json")) as f:
        return {k: int(v, 0) for k, v in json.load(f)["load"].items() if k != "comment"}


def arm64_image_size(image):
    """The memory an arm64 Image takes, its BSS included (the u64 at offset 16)"""
    if len(image) < 64 or struct.unpack_from("<I", image, 0x38)[0] != 0x644D5241:
        raise ValueError("not an arm64 Image (bad magic at 0x38)")
    return struct.unpack_from("<Q", image, 16)[0]


# the first member of stage 2's initrd: autolaunch writes stage 1's kernel log into its data (1 MiB, at
# initrd + 0x80, uncompressed) just before the hand-over, if it finds the magic there. Stage 2 sees /stage1-handoff.
LOG_HANDOFF_SIZE = 0x100000


def log_handoff():
    def record(name, data, mode):
        n = name.encode() + b"\0"
        h = [0, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(n), 0]
        r = b"070701" + b"".join(b"%08x" % v for v in h) + n
        return r + bytes(-len(r) % 4) + data + bytes(-len(data) % 4)
    out = record("stage1-handoff", b"MSLOG1 empty".ljust(63) + b"\n" + bytes(LOG_HANDOFF_SIZE - 64), 0o100600)
    assert out[0x80:0x87] == b"MSLOG1 "
    out += record("TRAILER!!!", b"", 0)
    return out + bytes(-len(out) % 512)


def el2_image(root, image, initrd, dtb, kernel, cmdline, boot, load):
    """root: stage 1's root folder, which gets the payload; image, initrd, dtb: stage 2's (dtb: the file's path, edited);
    kernel, cmdline: stage 1's; boot: port.json's; load: el2_layout()"""
    end = load["kernel_base"] + arm64_image_size(image)
    if end > load["dtb_base"]:
        raise ValueError("the kernel ends at %#x, over the device tree at %#x (el2-contract.json)" % (end, load["dtb_base"]))
    if len(initrd) > load["initrd_size"]:
        raise ValueError("the initrd is %d bytes, over its window of %d (el2-contract.json)" % (len(initrd), load["initrd_size"]))
    edit_dtb(dtb, boot["cmdline"], (load["initrd_base"], load["initrd_size"], len(initrd)))
    os.makedirs(root + "/payload", exist_ok=True)
    with open(dtb, "rb") as f:
        payload = {"Image": image, "initrd": initrd, "dtb": f.read()}
    for name, data in payload.items():
        with open(root + "/payload/" + name, "wb") as f:
            f.write(data)
    ramdisk = subprocess.run(["zstd", "-q", "-19", "-T6", "-c"], input=cpio(root), stdout=subprocess.PIPE, check=True).stdout
    return android_v0(kernel, ramdisk, boot, cmdline)


def check_size(path, limit):
    size = os.path.getsize(path)
    if size > limit:
        bb.fatal("%s: %d bytes, over the boot partition's %d (port.json boot.max_size)" % (os.path.basename(path), size, limit))
    bb.note("%s: %d of %d bytes" % (path, size, limit))
