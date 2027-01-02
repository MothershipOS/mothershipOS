"""The phone's own screen: a screen program, an icon or a letter that would fail on the phone stops the images"""
import os
import struct
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.join(HERE, "../..")
sys.path.insert(0, os.path.join(HERE, "../meta-mothership/lib"))
from mothership import screen, tree as T

def source(path):
    with open(os.path.join(REPO, path)) as f:
        return f.read()


def font(kind, first, last):
    """A font with nothing but a cmap for the characters first..last"""
    if kind == 12:
        sub = struct.pack(">HHIII3I", 12, 0, 28, 0, 1, first, last, 1)
    else:
        sub = struct.pack(">7H", 4, 32, 0, 4, 0, 0, 0) + struct.pack(">2H H 2H 2H 2H", last, 0xFFFF, 0, first, 0xFFFF, (1 - first) & 0xFFFF, 1, 0, 0)
    cmap = struct.pack(">2H2HI", 0, 1, 3, 10, 12) + sub
    return struct.pack(">I4H", 0x10000, 1, 0, 0, 0) + struct.pack(">4s3I", b"cmap", 0, 28, len(cmap)) + cmap


class Case(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.d = t.name

    def put(self, path, text=""):
        p = "%s/%s" % (self.d, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb" if isinstance(text, bytes) else "w") as f:
            f.write(text)

    def enable(self, unit):
        """As the images do it: the unit, and a link to it in the target's wants"""
        self.put("usr/lib/systemd/system/" + unit, source("dist/rootfs/etc/systemd/system/" + unit))
        wants = self.d + "/etc/systemd/system/graphical.target.wants"
        os.makedirs(wants, exist_ok=True)
        os.symlink("/usr/lib/systemd/system/" + unit, wants + "/" + unit)

    def test_the_screens_programs_start_with_the_phone(self):
        self.put("usr/lib/systemd/system/mship-home.service")
        r = screen.session(T.Tree(self.d))
        self.assertEqual([x.split(":")[0] for x in r], list(screen.SERVICES))
        os.remove(self.d + "/usr/lib/systemd/system/mship-home.service")
        for u in screen.SERVICES:
            self.enable(u)
        self.assertEqual(screen.session(T.Tree(self.d)), [])

    def test_no_compositor_is_left(self):
        for u in screen.SERVICES:
            self.enable(u)
        there = ["usr/bin/sway", "usr/local/bin/sway-mship", "usr/bin/swaybg", "usr/bin/wvkbd-mobintl", "usr/bin/foot", "usr/bin/grim",
                 "usr/sbin/seatd", "usr/lib/libwlroots-0.19.so", "usr/lib/libseat.so.1", "usr/lib/systemd/system/mship-sway.service"]
        # names that only look alike
        for p in there + ["usr/bin/footprint", "usr/share/X11/xkb/symbols/foot", "usr/lib/libseatbelt.so"]:
            self.put(p)
        self.assertEqual([x.split(":")[0] for x in screen.session(T.Tree(self.d))], sorted("/" + p for p in there))

    def test_icons(self):
        self.put("usr/lib/libgtk-4.so.1", b"\0go-next-symbolic\0/icons/go-next-symbolic.svg\0use-symbolic\0")
        self.put("usr/lib/libadwaita-1.so.0", b"\x16document-edit-symbolic\0tab-new-symbolic\0")
        self.put("usr/local/bin/mship-shell", b"xtab-new-symbolic.svg")
        r = screen.icons(T.Tree(self.d))
        self.assertEqual([x.split(":")[0] for x in r], ["document-edit-symbolic"])

    def test_letters(self):
        self.assertEqual(screen.letters(font(12, 0x26A0, 0x26A2)), {0x26A0, 0x26A1, 0x26A2})
        self.assertEqual(screen.letters(font(4, 0xB0, 0xB2)), {0xB0, 0xB1, 0xB2})
        self.put("system/usr/share/fonts/a.ttf", font(4, 0xB0, 0xB2))
        self.put("crates/shell/src/a.rs", '// \u2014\nlet a = "\u00b0 \U0001F512";\n')
        self.put("crates/mship-dev/src/a.rs", 'let a = "\u2713";\n')
        r = screen.glyphs(T.Tree(self.d + "/system"), self.d + "/crates")
        self.assertEqual(len(r), 1, r)
        self.assertIn("U+1F512, shell/src/a.rs", r[0])


if __name__ == "__main__":
    unittest.main()
