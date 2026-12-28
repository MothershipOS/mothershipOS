"""The el2 two-image nesting, on a synthetic boot image: python3 -m unittest discover yocto/tests"""
import gzip
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "../meta-mothership/lib"))
from mothership import bootimage


class Case(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.d = t.name

    def put(self, path, data=b""):
        p = "%s/%s" % (self.d, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as f:
            f.write(data if isinstance(data, bytes) else data.encode())

    def stage1(self, boot, ramdisk):
        """A synthetic stage-1 Android image: a named kernel and a gzip-compressed ramdisk"""
        return bootimage.android_v0(b"STAGE1-KERNEL+DTB", gzip.compress(ramdisk), boot)

    def placeholder_ramdisk(self):
        """A valid newc archive carrying the four entries the nesting replaces (plus dirs)"""
        for name in ("payload/Image", "payload/initrd", "payload/dtb", "bin/autolaunch"):
            self.put("s1/" + name, "PLACEHOLDER:" + name)
        self.put("s1/etc/keep", "untouched")
        return bootimage.cpio(self.d + "/s1")

    BOOT = {"page_size": 2048, "base": "0x0", "kernel_offset": "0x8000",
            "ramdisk_offset": "0x1000000", "tags_offset": "0x100", "cmdline": "stage1 console=tty0 ro"}

    def test_nest_replaces_the_four_entries(self):
        stage1 = self.stage1(self.BOOT, self.placeholder_ramdisk())
        image, initrd, dtb, auto = b"MSHIP-IMAGE", b"MSHIP-INITRD-DATA", b"STAGE2-DTB", b"AUTOLAUNCH-BIN"
        # identity compressor keeps the test off zstd; android_v0 embeds the ramdisk verbatim
        out = bootimage.nest(stage1, image, initrd, dtb, auto, compress=lambda b: b)

        self.assertEqual(out[:8], b"ANDROID!")
        p = bootimage.parse_android_boot(out)
        # stage-1's kernel, cmdline and load addresses are kept verbatim
        self.assertEqual(p["kernel"], b"STAGE1-KERNEL+DTB")
        self.assertEqual(p["cmdline"], "stage1 console=tty0 ro")
        self.assertEqual((p["page_size"], p["kernel_addr"], p["ramdisk_addr"], p["tags_addr"]),
                         (2048, 0x8000, 0x1000000, 0x100))
        # exactly the four payload entries swapped; everything else survives
        entries = bootimage.cpio_entries(p["ramdisk"])
        self.assertEqual(entries["payload/Image"], image)
        self.assertEqual(entries["payload/initrd"], initrd)
        self.assertEqual(entries["payload/dtb"], dtb)
        self.assertEqual(entries["bin/autolaunch"], auto)
        self.assertEqual(entries["etc/keep"], b"untouched")

    def test_nest_output_is_a_valid_android_image(self):
        stage1 = self.stage1(self.BOOT, self.placeholder_ramdisk())
        out = bootimage.nest(stage1, b"I", b"R", b"D", b"A", compress=lambda b: b)
        # the header's sizes match what the parser slices back out (self-consistent image)
        ksize, _, rsize = struct.unpack_from("<3I", out, 8)
        p = bootimage.parse_android_boot(out)
        self.assertEqual((ksize, rsize), (len(p["kernel"]), len(p["ramdisk"])))
        self.assertEqual(len(out) % p["page_size"], 0)

    def test_gzip_ramdisk_is_accepted(self):
        stage1 = self.stage1(self.BOOT, self.placeholder_ramdisk())
        out = bootimage.nest(stage1, b"I", b"R", b"D", b"A", compress=lambda b: gzip.compress(b))
        entries = bootimage.cpio_entries(gzip.decompress(bootimage.parse_android_boot(out)["ramdisk"]))
        self.assertEqual((entries["payload/Image"], entries["bin/autolaunch"]), (b"I", b"A"))

    def test_missing_placeholder_is_an_error(self):
        # a stage-1 whose ramdisk lacks bin/autolaunch must fail loudly, never ship an empty entry
        for name in ("payload/Image", "payload/initrd", "payload/dtb"):
            self.put("bad/" + name, "x")
        bad = self.stage1(self.BOOT, bootimage.cpio(self.d + "/bad"))
        with self.assertRaises(ValueError):
            bootimage.nest(bad, b"I", b"R", b"D", b"A", compress=lambda b: b)

    def test_cpio_replace_reports_unknown_names(self):
        raw = self.placeholder_ramdisk()
        with self.assertRaises(ValueError):
            bootimage.cpio_replace(raw, {"no/such/entry": b"x"})

    def test_parse_android_boot_rejects_non_android(self):
        with self.assertRaises(ValueError):
            bootimage.parse_android_boot(b"NOPE" + bytes(100))

    def test_dtb_payload_edits(self):
        if not shutil.which("dtc") or not shutil.which("fdtput"):
            self.skipTest("no dtc/fdtput")
        dts = b"/dts-v1/; / { #address-cells = <2>; #size-cells = <2>; chosen { }; };"
        blob = subprocess.run(["dtc", "-q", "-I", "dts", "-O", "dtb"], input=dts, capture_output=True, check=True).stdout
        out = bootimage.dtb_payload_edits(blob, "0xa0000000", "0x3000000",
                                          [{"name": "removed", "addr": "0x88f00000", "size": "0x1c00000"}], 0x1000)
        txt = subprocess.run(["dtc", "-q", "-I", "dtb", "-O", "dts"], input=out, capture_output=True, check=True).stdout.decode()
        self.assertIn("memory@a0000000", txt)        # the mappable payload window
        self.assertIn("removed@88f00000", txt)       # a no-map reserved region
        self.assertIn("no-map", txt)
        self.assertIn("linux,initrd-start", txt)
        self.assertIn("linux,initrd-end", txt)
        # /reserved-memory must carry the cells + ranges, else its reg wouldn't parse (fdtput -p omits them)
        self.assertIn("#address-cells = <0x02>", txt)
        self.assertIn("#size-cells = <0x02>", txt)
        self.assertRegex(txt, r"reserved-memory\s*{[^}]*ranges;")

    def _arm64_image(self, image_size):
        # a minimal arm64 Image header: magic 0x644d5241 at 0x38, image_size (u64) at 0x10
        h = bytearray(64)
        struct.pack_into("<I", h, 0x38, 0x644D5241)
        struct.pack_into("<Q", h, 0x10, image_size)
        return bytes(h)

    def test_arm64_image_size(self):
        self.assertEqual(bootimage.arm64_image_size(self._arm64_image(0x2A40000)), 0x2A40000)
        self.assertEqual(bootimage.arm64_image_size(self._arm64_image(0)), 0)       # unset is allowed
        with self.assertRaises(ValueError):
            bootimage.arm64_image_size(b"not an Image" + bytes(64))


if __name__ == "__main__":
    unittest.main()
