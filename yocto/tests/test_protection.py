"""No build for a phone that forgets what protects a speaker: python3 -m unittest discover yocto/tests"""
import copy
import glob
import json
import os
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
TOP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..")
sys.path.insert(0, TOP + "/yocto/meta-mothership/lib")
from mothership import protection as P

with open(TOP + "/crates/mship-core/tests/protection-cases.json") as f:
    CASES = json.load(f)

PATCH = '--- a/x.c\n+++ b/x.c\n@@ -1 +1,3 @@\n+\t.name = "Speaker Protection",\n+\tlimit("Emitter", 30);\n-\t"Gone"\n'
UCM = """SectionDevice."Speaker" {
	Value {
		PlaybackPCM "hw:${CardId},0"
	}
}
SectionDevice."Earpiece" {
	Value {
		PlaybackPCM "hw:${CardId},2"
	}
}
SectionDevice."Headphones" {
	Value {
		PlaybackPCM "hw:${CardId},2"
		JackControl "Headphone Jack"
	}
}
SectionDevice."Mic" {
	Value {
		CapturePCM "hw:${CardId},3"
	}
}
"""


class Protection(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.top = t.name
        self.good()

    def put(self, path, text):
        p = "%s/devices/p/%s" % (self.top, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text if isinstance(text, str) else json.dumps(text))

    def good(self):
        """An invented phone with everything"""
        self.audio = copy.deepcopy(CASES["good"])
        self.etc = "rootfs/etc/mothership/"
        self.put(self.etc + "audio.json", self.audio)
        self.put(self.etc + "device.json", {"hardware": {"audio": True}, "wake": {"key": True, "touch": True, "network": "not shown"}, "dp_audio": {"card": "c", "device": 1, "mixer": [["DISPLAY_PORT_RX Audio Mixer MultiMedia2", "1"]]}})
        self.put("handles.json", {"audio:speaker": {"driver": "x"}, "audio:earpiece": {"driver": "x"}})
        self.put("kernel/patches/0001-amp.patch", PATCH)
        self.put("kernel/configs/p-host.config", "CONFIG_AMP=m\n")
        self.put("docs/audio.md", "# Audio\n## Speaker protection\n")
        self.put("rootfs/usr/share/alsa/ucm2/conf.d/x/p.conf", UCM)
        self.put("rootfs/etc/wireplumber/wireplumber.conf.d/50-p.conf", '# alsa_output.old\nmatches = [ { node.name = "alsa_output.platform-sound.HiFi__Speaker__sink" } ]\n')

    def found(self):
        return P.mistakes(self.top, "p")

    def test_a_speech_path(self):
        good = {"pcm": "P", "output": {"control": "O", "earpiece": "L"}, "volume": {"control": "V", "earpiece": [11, 15, 20]}, "mic": "M", "state": "S"}
        self.assertEqual(P.read({"voice": good}), ({}, []))
        for change in ({"pcm": "TODO"}, {"output": {"control": "O"}}, {"volume": {"control": "V", "earpiece": [20, 11]}}, {"volume": {"control": "V", "earpiece": [20]}}, {"volume": {"control": "V", "earpiece": [-1, 3]}},
                       {"volume": {"control": "V"}}, {"volume": {"control": "V", "earpiece": [1, 2], "speaker": [1, 2]}}, {"more": 1}, {"mic": None}):
            self.assertEqual(len(P.read({"voice": dict(good, **change)})[1]), 1, change)

    def test_a_phone_that_forgets_something(self):
        """The same cases as crates/mship-core/src/protection.rs"""
        self.assertEqual(P.read(CASES["good"])[1], [])
        self.assertEqual(self.found(), [])
        for c in CASES["forgets"]:
            a = copy.deepcopy(CASES["good"])
            for at, new in c["change"].items():
                *way, key = at.split("/")[1:]
                o = a
                for w in way:
                    o = o[w]
                if new is None:
                    del o[key]
                else:
                    o[key] = new
            named, bad = P.read(a)
            self.assertEqual(len(bad), 1, (c, bad))
            self.assertIn(c["says"], bad[0], c)
            self.assertNotIn(c["output"], named)
            self.assertEqual(len(named), len(P.read(CASES["good"])[0]) - 1)
            self.put(self.etc + "audio.json", a)
            self.assertTrue(self.found(), c)

    def test_the_port_has_to_have_it(self):
        a = lambda **k: json.dumps(dict(CASES["good"], **k))
        swap = lambda old, new: json.dumps(CASES["good"]).replace(old, new)
        ucm, conf = "rootfs/usr/share/alsa/ucm2/conf.d/x/p.conf", "rootfs/etc/wireplumber/wireplumber.conf.d/60-more.conf"
        without = lambda k: json.dumps({n: v for n, v in CASES["good"].items() if n != k})
        for path, text, why in (
                ("kernel/patches/0001-amp.patch", PATCH.replace('+\t.name', '-\t.name'), 'doesn\'t make the control "Speaker Protection"'),
                ("kernel/patches/0001-amp.patch", PATCH.replace('Emitter', 'Other'), 'doesn\'t make the control "Emitter"'),
                (self.etc + "audio.json", swap("0001-amp.patch", "0002-amp.patch"), "no file of the port's"),
                (self.etc + "audio.json", swap("0001-amp.patch", "../../docs/audio.md"), "no file of the port's"),
                ("kernel/configs/p-host.config", "# CONFIG_AMP is not set\n", "CONFIG_AMP isn't set"),
                ("docs/audio.md", "# Audio\n", "no heading #speaker-protection"),
                (self.etc + "audio.json", swap("docs/audio.md#speaker-protection", "docs/audio.md"), "no heading #"),
                (self.etc + "audio.json", swap("docs/audio.md", "docs/none.md"), "isn't in the port"),
                (self.etc + "audio.json", without("speaker"), "audio.json doesn't name it"),
                (self.etc + "audio.json", a(earpiece={"protection": {"kind": "none", "why": "not looked at"}}), "says that nothing protects it"),
                (self.etc + "audio.json", a(woofer="alsa_output.x"), "woofer: not in the contract"),
                (ucm, UCM + UCM.replace('"Speaker"', '"Woofer"', 1), '"Woofer" and audio.json'),
                (ucm, UCM.replace('\t\tJackControl "Headphone Jack"\n', ""), "a speaker in the phone needs a protection"),
                (conf, 'node.name = "alsa_output.platform-sound.stereo"', "names the output alsa_output.platform-sound.stereo"),
                (conf, 'factory.name = api.alsa.pcm.sink', "an output of its own"),
                ("rootfs/etc/asound.conf", "pcm.x { type hw card 0 }", "past audio.json"),
                (self.etc + "device.json", {"dp_audio": {"mixer": [["TERT_MI2S_RX Audio Mixer MultiMedia2", "1"]]}}, "isn't an external display"),
                (self.etc + "audio.json", "{,}", "not JSON")):
            self.put(path, text)
            r = self.found()
            self.assertTrue(any(why in x for x in r), (path, why, r))
            if path in (conf, "rootfs/etc/asound.conf"):
                os.remove("%s/devices/p/%s" % (self.top, path))
            self.good()
            self.assertEqual(self.found(), [], path)
        os.remove("%s/devices/p/%saudio.json" % (self.top, self.etc))
        r = "\n".join(self.found())
        for why in ("audio:speaker is in handles.json", "Speaker", "Earpiece", "Headphones"):
            self.assertIn(why, r)

    def test_it_stops_the_build(self):
        """./build's own check, also with the handle ignored"""
        for path in ("handles.json",):
            with open(TOP + "/" + path) as f, open(self.top + "/" + path, "w") as g:
                g.write(f.read())
        self.put("port.json", {"soc": "S1"})
        run = lambda: subprocess.run([sys.executable, "-B", P.__file__.replace("protection.py", "handles.py"), "check", self.top, "p"],
                                     capture_output=True, text=True, env=dict(os.environ, MSHIP_IGNORE_HANDLES="*", MSHIP_RELEASE=""))
        self.assertEqual(run().returncode, 0, run().stderr)
        self.put(self.etc + "audio.json", dict(CASES["good"], speaker="alsa_output.platform-sound.HiFi__Speaker__sink"))
        self.assertEqual(run().returncode, 1)
        self.assertIn("speaker protection: audio.json: speaker: it doesn't say what protects it", run().stderr)

    def test_the_template_is_refused(self):
        with open(TOP + "/docs/audio.json.example") as f:
            bad = P.read(json.load(f))[1]
        self.assertEqual([b.split(":")[0] for b in bad], ["speaker", "earpiece", "headphones"])

    def test_the_ports_as_they_stand(self):
        for d in glob.glob(TOP + "/devices/*/port.json"):
            self.assertEqual(P.mistakes(TOP, os.path.basename(os.path.dirname(d))), [], d)


if __name__ == "__main__":
    unittest.main()
