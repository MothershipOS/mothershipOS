"""./build finds the phones by their folders: python3 -m unittest discover yocto/tests"""
import glob
import json
import os
import shutil
import subprocess
import tempfile
import unittest

TOP = os.path.realpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../.."))


def build(top, *args):
    return subprocess.run([top + "/build", *args], capture_output=True, text=True, env={"PATH": os.environ["PATH"], "HOME": "/nonexistent"})


class Case(unittest.TestCase):
    def test_two_targets_for_each_device(self):
        r = build(TOP)
        devices = [p.split("/")[-2] for p in sorted(glob.glob(TOP + "/devices/*/port.json"))]
        self.assertEqual([l.split()[0] for l in r.stdout.splitlines()], ["%s-%s" % (d, how) for d in devices for how in ("uboot", "el2")])
        self.assertEqual(r.returncode, 0)

    def test_unknown_target(self):
        for name in ("nope", "nio", "nio-.*", ""):
            r = build(TOP, name)
            self.assertEqual((r.returncode, r.stdout), (1, ""))
            self.assertIn('no target "%s"' % name, r.stderr)
            self.assertIn(build(TOP).stdout, r.stderr)

    def test_a_new_device(self):
        """port.json is all it takes; the kernel needs no patches"""
        with tempfile.TemporaryDirectory() as d:
            shutil.copy(TOP + "/build", d)
            self.assertIn("git submodule update", build(d).stderr)
            os.makedirs(d + "/devices/new")
            with open(d + "/devices/new/port.json", "w") as f:
                json.dump({"name": "New Phone", "soc": "SM1", "boot": {"boots": "uboot"}}, f)
            rows = [l.split("  ") for l in build(d).stdout.splitlines()]
            self.assertEqual([(r[0], r[-1].strip()) for r in rows], [("new-uboot", "boots"), ("new-el2", "no el2/sm1-EL2 yet")])
            r = build(d, "new-el2")
            self.assertEqual((r.returncode, len(r.stderr.splitlines())), (1, 1))


if __name__ == "__main__":
    unittest.main()
