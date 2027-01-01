"""Skia's pins agree with each other: python3 -m unittest discover yocto/tests"""
import glob
import os
import re
import tomllib
import unittest

TOP = os.path.realpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../.."))
LAYER = TOP + "/yocto/meta-mothership"
SKIA = LAYER + "/recipes-graphics/skia"


def read(path):
    with open(path) as f:
        return f.read()


def toml(path):
    with open(path, "rb") as f:
        return tomllib.load(f)


def versions(lock):
    return {p["name"]: p["version"] for p in toml(lock)["package"] if p["name"] in ("skia-safe", "skia-bindings")}


class Skia(unittest.TestCase):
    def setUp(self):
        (self.recipe,) = glob.glob(SKIA + "/skia-binaries_*.bb")
        self.version = re.search(r"_(.+)\.bb$", self.recipe)[1]
        self.smoke = toml(SKIA + "/files/Cargo.toml")["dependencies"]["skia-safe"]
        self.liquid = toml(TOP + "/crates/mship-liquid/Cargo.toml")

    def test_the_recipe_builds_the_version_the_sources_use(self):
        both = {"skia-safe": self.version, "skia-bindings": self.version}
        self.assertEqual(versions(SKIA + "/files/Cargo.lock"), both)
        self.assertEqual(versions(TOP + "/Cargo.lock"), both)
        for d in self.smoke, self.liquid["dependencies"]["skia-safe"]:
            self.assertEqual(d["version"], "=" + self.version)

    def test_the_phone_asks_for_what_the_recipe_builds(self):
        phone = self.liquid["dependencies"]["skia-safe"]
        self.assertFalse(phone["default-features"])
        self.assertEqual(set(phone["features"]), set(self.smoke["features"]) | {"binary-cache"})

    def test_the_program_and_its_users_link_the_same_libraries(self):
        flags = re.compile(r'^RUSTFLAGS(?::append)? \+?= " ?(.*)"$', re.M)
        self.assertEqual(flags.search(read(self.recipe))[1], flags.search(read(LAYER + "/classes/mothership-skia.bbclass"))[1])


if __name__ == "__main__":
    unittest.main()
