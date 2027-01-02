"""The phone's own screen: without its programs, or with a compositor beside them, there are no images"""
import os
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
                 "usr/sbin/seatd", "usr/lib/libwlroots-0.19.so", "usr/lib/libseat.so.1", "usr/lib/libgtk-4.so.1", "usr/lib/libadwaita-1.so.0", "usr/lib/systemd/system/mship-sway.service"]
        # names that only look alike
        for p in there + ["usr/bin/footprint", "usr/share/X11/xkb/symbols/foot", "usr/lib/libseatbelt.so"]:
            self.put(p)
        self.assertEqual([x.split(":")[0] for x in screen.session(T.Tree(self.d))], sorted("/" + p for p in there))


if __name__ == "__main__":
    unittest.main()
