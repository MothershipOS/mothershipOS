"""The phone's own screen: a session, an icon or a letter that would fail on the phone stops the images"""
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

UNIT = "usr/lib/systemd/system/mship-sway.service"
CONF = "usr/share/mothership/sway.conf"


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
        self.example = source("crates/mship-system/src/device.conf.example")

    def put(self, path, text=""):
        p = "%s/%s" % (self.d, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb" if isinstance(text, bytes) else "w") as f:
            f.write(text)

    def session(self, conf=None, unit=None):
        for p in ("usr/bin/swaybg", "usr/bin/wvkbd-mobintl", "usr/local/bin/mship", "usr/local/bin/mship-shell"):
            self.put(p)
        self.put(UNIT, unit or source("dist/rootfs/etc/systemd/system/mship-sway.service"))
        self.put(CONF, conf or source("dist/rootfs/" + CONF))
        return screen.session(T.Tree(self.d), self.example)

    def test_the_session_as_it_is(self):
        self.assertEqual(self.session(), [])

    def test_a_configuration_that_isnt_ours(self):
        self.assertIn("isn't told its configuration", self.session(unit="[Service]\nExecStart=/usr/bin/sway\n")[0])
        r = self.session("swaynag_command -\ninclude /etc/sway/config\n")
        self.assertEqual(len(r), 1, r)
        self.assertIn("line 2: includes /etc/sway/config", r[0])

    def test_what_a_configuration_names(self):
        r = "\n".join(self.session("output * bg /usr/share/backgrounds/sway/x.png fill\nexec --no-startup-id gone -x\nbindsym Print exec grim\n"))
        for want in ("no `swaynag_command -`", "line 1: names /usr/share/backgrounds/sway/x.png", "line 2: starts gone", "line 3: starts grim"):
            self.assertIn(want, r)
        self.assertEqual(len(r.splitlines()), 4, r)

    def test_what_sway_says(self):
        self.session()
        seen = []
        r = screen.session(T.Tree(self.d), self.example, lambda text: seen.append(text) or ["no"])
        self.assertTrue(r[-1].endswith("sway: no"))
        self.assertIn("map_to_output", seen[0])     # the phone's part with it
        self.assertNotIn("\ninclude ", seen[0])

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
