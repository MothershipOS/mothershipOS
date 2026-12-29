"""The boot images, from made-up parts: python3 -m unittest discover yocto/tests"""
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
TOP = os.path.realpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../.."))
sys.path.insert(0, TOP + "/yocto/meta-mothership/lib")
from mothership import bootimage

BOOT = {"page_size": 4096, "base": "0x0", "kernel_offset": "0x8000", "ramdisk_offset": "0x10000000", "tags_offset": "0x100", "cmdline": "a=b c,d quiet"}
LOAD = {"kernel_base": 0x81c00000, "dtb_base": 0x84c00000, "initrd_base": 0xa0000000, "initrd_size": 0x3000000}


def arm64_image(size):
    """An arm64 Image's header: the magic and how much memory it takes"""
    h = bytearray(64)
    struct.pack_into("<I", h, 0x38, 0x644D5241)
    struct.pack_into("<Q", h, 0x10, size)
    return bytes(h)


class Case(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.d = t.name

    def put(self, path, data, mode=0o644):
        p = "%s/%s" % (self.d, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as f:
            f.write(data)
        os.chmod(p, mode)
        return p

    def board(self):
        for t in ("dtc", "fdtput", "fdtget"):
            if not shutil.which(t):
                self.skipTest("no " + t)
        dts = b"/dts-v1/; / { #address-cells = <2>; #size-cells = <2>; reserved-memory { #address-cells = <2>; #size-cells = <2>; ranges; }; };"
        return self.put("board.dtb", subprocess.run(["dtc", "-q", "-I", "dts", "-O", "dtb"], input=dts, capture_output=True, check=True).stdout)

    def get(self, *a):
        return subprocess.run(["fdtget", *a], capture_output=True, text=True).stdout.strip()

    def test_android_image(self):
        i = bootimage.android_v0(b"K" * 5000, b"R" * 10, BOOT, "x=y")
        self.assertEqual((i[:8], len(i), struct.unpack_from("<4I", i, 8)), (b"ANDROID!", 4096 * 4, (5000, 0x8000, 10, 0x10000000)))
        self.assertEqual((i[4096:4097], i[4096 * 3:4096 * 3 + 1], i[64:68]), (b"K", b"R", b"x=y\0"))
        with self.assertRaises(AssertionError):
            bootimage.android_v0(b"K", b"R", BOOT, "x" * 512)

    def test_cpio(self):
        self.put("r/init", b"x", 0o755)
        self.put("r/data", b"y", 0o640)
        os.symlink("init", self.d + "/r/l")
        out = subprocess.run(["cpio", "-tvn", "--quiet"], input=bootimage.cpio(self.d + "/r"), capture_output=True, check=True).stdout.decode()
        rows = [l.split() for l in out.splitlines()]
        self.assertEqual([(r[0], r[2], r[3]) for r in rows], [("-rw-r--r--", "0", "0"), ("-rwxr-xr-x", "0", "0"), ("lrwxrwxrwx", "0", "0")])

    def test_command_line_in_the_device_tree(self):
        p = self.board()
        bootimage.edit_dtb(p, "a=b c,d quiet")
        self.assertEqual(self.get(p, "/chosen", "bootargs"), "a=b c,d quiet")
        self.assertEqual(self.get("-l", p, "/reserved-memory"), "")
        with open(p, "rb") as f:
            before = f.read()
        bootimage.edit_dtb(p)
        with open(p, "rb") as f:
            self.assertEqual(f.read(), before)

    def test_el2_image(self):
        if not shutil.which("zstd"):
            self.skipTest("no zstd")
        dtb, initrd = self.board(), bootimage.log_handoff() + b"INITRAMFS"
        self.put("root/bin/autolaunch", b"A", 0o755)
        kernel = arm64_image(0x2A00000)
        i = bootimage.el2_image(self.d + "/root", kernel, initrd, dtb, b"STAGE1", "s=1", BOOT, LOAD)
        ksize, kaddr, rsize, raddr = struct.unpack_from("<4I", i, 8)
        self.assertEqual((kaddr, raddr, i[64:68], i[4096:4096 + ksize]), (0x8000, 0x10000000, b"s=1\0", b"STAGE1"))
        os.makedirs(self.d + "/out")
        raw = subprocess.run(["zstd", "-dqc"], input=i[8192:8192 + rsize], capture_output=True, check=True).stdout
        subprocess.run(["cpio", "-idm", "--quiet"], input=raw, cwd=self.d + "/out", check=True)
        for name, data in (("payload/Image", kernel), ("payload/initrd", initrd), ("bin/autolaunch", b"A")):
            with open(self.d + "/out/" + name, "rb") as f:
                self.assertEqual(f.read(), data, name)
        p = self.d + "/out/payload/dtb"
        self.assertEqual(self.get(p, "/chosen", "bootargs"), BOOT["cmdline"])
        self.assertEqual(self.get("-t", "x", p, "/reserved-memory/memory@a0000000", "reg"), "0 a0000000 0 3000000")
        self.assertEqual([self.get("-t", "x", p, "/chosen", "linux,initrd-" + e) for e in ("start", "end")], ["a0000000", "%x" % (0xa0000000 + len(initrd))])

    def test_el2_image_overlaps(self):
        make = lambda image, initrd: bootimage.el2_image(self.d, image, initrd, None, b"", "", BOOT, LOAD)
        with self.assertRaisesRegex(ValueError, "over the device tree"):
            make(arm64_image(0x3000001), b"")
        with self.assertRaisesRegex(ValueError, "over its window"):
            make(arm64_image(0x1000), bytes(0x3000001))
        with self.assertRaisesRegex(ValueError, "not an arm64 Image"):
            make(bytes(64), b"")

    def test_log_handoff(self):
        h = bootimage.log_handoff()
        self.assertEqual((h[0x80:0x87], len(h) % 512), (b"MSLOG1 ", 0))
        self.assertEqual(subprocess.run(["cpio", "-t", "--quiet"], input=h, capture_output=True, check=True).stdout, b"stage1-handoff\n")

    def test_contract(self):
        load = bootimage.el2_layout(TOP)
        self.assertEqual(sorted(load), sorted(LOAD))
        for k, v in load.items():
            self.assertEqual(v % 0x1000, 0, k)


if __name__ == "__main__":
    unittest.main()
