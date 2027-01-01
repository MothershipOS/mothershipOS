"""The image check finds what is missing: python3 -m unittest discover yocto/tests"""
import glob
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "../meta-mothership/lib"))
from mothership import handles as H, kernel, tree as T


class Case(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.d = t.name

    def put(self, path, text="", mode=0o644):
        p = "%s/%s" % (self.d, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb" if isinstance(text, bytes) else "w") as f:
            f.write(text)
        os.chmod(p, mode)

    def tree(self):
        return T.Tree(self.d + "/system", self.d + "/port")

    def test_links_across_layers(self):
        self.put("system/usr/bin/real")
        os.symlink("usr/bin", self.d + "/system/bin")
        self.put("port/etc/x")
        os.symlink("/bin/real", self.d + "/port/etc/link")
        os.symlink("/bin/gone", self.d + "/port/etc/dead")
        self.assertTrue(self.tree().exists("/etc/link"))
        self.assertFalse(self.tree().exists("/etc/dead"))

    def test_services(self):
        self.put("system/etc/passwd", "root:x:0:0::/:/bin/sh\n")
        self.put("system/usr/bin/there")
        self.put("system/bin/sh")
        self.put("port/etc/systemd/system/a.service", "[Unit]\nRequires=no.service\n[Service]\nUser=who\nExecStartPre=-/usr/bin/there -x\nExecStart=/usr/bin/gone\n")
        self.put("port/etc/systemd/system/b.service", "[Service]\nExecStart=/bin/sh -c 'x=$(there | nothere -1); echo $x > /f'\n")
        r = "\n".join(T.units(self.tree()))
        for want in ("a.service: ExecStart starts /usr/bin/gone", "no.service", "user who", "b.service: runs nothere"):
            self.assertIn(want, r)
        self.assertEqual(len(r.splitlines()), 4, r)

    def test_a_service_of_something_put_on_later(self):
        self.put("system/usr/lib/systemd/system/t.service", "[Unit]\nConditionPathExists=/var/lib/t\n[Service]\nExecStart=/var/lib/t --restore\n")
        self.assertEqual(T.units(self.tree()), [])
        self.put("system/usr/lib/systemd/system/t.service", "[Unit]\nConditionPathExists=/var/lib/u\n[Service]\nExecStart=/var/lib/t\n")
        self.assertEqual(len(T.units(self.tree())), 1)

    def test_scripts(self):
        self.put("system/bin/sh")
        self.put("system/usr/bin/cut")
        self.put("port/usr/local/lib/mothership/x", "#!/bin/sh\n# comment, words\nf() { cut -c1; }\nn=0; while [ $n -lt 3 ]; do sleep 1; done\nA=$(cut -b1 y | sha256sum)\nf \"it's a; b\"\n", 0o755)
        self.assertEqual([p.split(": ")[1] for p in T.scripts(self.tree(), "/usr/local/lib/mothership")],
                         ["runs sha256sum, which is missing", "runs sleep, which is missing"])

    def test_commands_in_scripts(self):
        """Arithmetic and quotes inside $(...) inside quotes run nothing; what $(...) runs is still seen"""
        c = lambda t: sorted(T.commands("#!/bin/sh\n" + t))
        self.assertEqual(c("n=$((n + 1)); [ $((0x$v & 1)) -eq 0 ] && one"), ["one"])
        self.assertEqual(c('echo "$1: $([ $(($5 & 128)) != 0 ] && echo "resets ($t)" || echo "no") after $(two $(($2 & 15)) $S) ms"'), ["two"])
        self.assertEqual(c('echo "x $(($(three 74) & 3)) (0 A, 1 B)"; four'), ["four", "three"])
        self.assertEqual(c("A=\"$(five 'it)s' \"$(six)\")\" seven | eight \\\n  nine"), ["eight", "five", "seven", "six"])
        self.assertEqual(c('case $t in 1) t=warm;; 4) ten;; esac\nfor i in a b; do r "$(eleven %02x $(($2 + i)))"; done\nr() { twelve; }'), ["eleven", "ten", "twelve"])
        self.assertEqual(c("a 'b; c' \"d; e\"; dd skip=\"$1\" 2>/dev/null | sed -n 's/^08: \\([0-9]\\)$/x/p'"), ["a", "dd", "sed"])

    def test_libraries(self):
        cc = shutil.which("aarch64-linux-gnu-gcc")
        if not cc:
            self.skipTest("no aarch64-linux-gnu-gcc")
        os.makedirs(self.d + "/system/usr/bin")
        subprocess.run([cc, "-x", "c", "-", "-o", self.d + "/system/usr/bin/p"], input=b"int main(){return 0;}", check=True)
        r = "\n".join(T.libraries(self.tree()))
        self.assertIn("libc.so.6", r)
        self.assertIn("loader", r)
        self.put("system/usr/lib/libc.so.6")
        self.put("system/lib/ld-linux-aarch64.so.1")
        self.assertEqual(T.libraries(self.tree()), [])

    def test_port_answers(self):
        good = {"panel": {"refresh_hz": 60, "dpi": 400, "scale": 2, "top_inset": 0}, "home_key": 0, "hardware": {k: "not ported" for k in T.HARDWARE}}
        self.put("port/etc/mothership/device.json", json.dumps(good))
        self.assertEqual(T.port_answers(self.tree()), [])
        bad = json.loads(json.dumps(good))
        del bad["hardware"]["location"]
        bad["hardware"]["audio"] = True
        bad["hardware"]["wifi"] = False
        bad["panel"]["dip"] = bad["panel"].pop("dpi")
        self.put("port/etc/mothership/device.json", json.dumps(bad))
        self.assertEqual(len(T.port_answers(self.tree())), 4)
        self.assertEqual(len(T.port_answers(self.tree(), {"location", "wifi"})), 2)
        self.put("port/etc/mothership/device.json", json.dumps(dict(good, data={"wifi/mac": "its address", "/abs": "x", "mship-images/state": "x", "a": ""})))
        self.assertEqual([p.split(":")[1] for p in T.port_answers(self.tree())], [" data./abs", " data.mship-images/state", " data.a"])
        self.put("port/etc/mothership/device.json", "{,}")
        self.assertIn("not JSON", T.port_answers(self.tree())[0])

    def test_hardware_keys_are_the_same_everywhere(self):
        top = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..")
        with open(os.path.join(top, "crates/mship-check/src/list.rs")) as f:
            rust = f.read().split("pub const HARDWARE: &[&str] = &[")[1].split("]")[0]
        self.assertEqual(set(json.loads("[" + rust + "]")), set(T.HARDWARE))
        with open(os.path.join(top, "handles.json")) as f:
            used = {h["hardware"] for h in json.load(f).values() if isinstance(h, dict) and "hardware" in h}
        self.assertLessEqual(used, set(T.HARDWARE))

    def test_handles(self):
        need = {"a:0": {"hardware": "audio", "config": "audio.json"}, "a:1": {"hardware": "audio"}, "g:0": {"hardware": "location"}, "t:0": {}, "k:0": {}}
        have = {"a:0": {"devices": ["x"]}, "a:1": {"devices": ["x"]}, "t:0": {"driver": "tt"}}
        gone = H.missing(need, have, {"audio": True}, lambda n: False)
        self.assertEqual(sorted(gone), ["a:0", "g:0", "k:0"])
        self.assertEqual(H.missing(need, have, {"audio": "no sound yet"}, lambda n: True)["a:1"], "no sound yet")
        self.assertEqual([sorted(x) for x in H.split(gone, H.names("a:*,k:0"))], [["g:0"], ["a:0", "k:0"]])
        self.assertEqual(H.split(gone, ["*"])[0], {})
        self.assertEqual(len(H.mistakes(need, {"zz:0": {}}, ["a:*", "mic"])), 2)

    def test_what_wakes_it_is_said(self):
        need = {"w:0": {"hardware": "wifi", "wake": "network"}, "k:0": {"wake": "key"}, "m:0": {"hardware": "cellular", "wake": "call"}}
        ask = lambda wake: H.unsaid(need, {"wifi": True, "cellular": "none"}, wake)
        self.assertEqual(ask({"network": "not shown yet", "key": True}), [])  # a phone without a modem needn't say
        for bad in ({"key": True}, {"network": " ", "key": True}, {"network": False, "key": True}, {"network": True, "key": True, "keys": True}):
            self.assertEqual(len(ask(bad)), 1, bad)

    def test_handles_are_proven(self):
        class Kernel:
            has = staticmethod(lambda m: m == "there")
            for_compatible = staticmethod(lambda c: ["m"] if c == "a,driven" else [])
        on = [["a,driven"], ["a,exact", "a,driven"], ["a,alone"], ["a,core"]]
        p = lambda *c, **k: {"h:0": dict(devices=list(c), **k)}
        for good in (p("a,driven"), p("a,exact"), p("a,core"), p("a,alone", driver="there")):
            self.assertEqual(H.unproven(good, on, Kernel, ["a,c*"]), {})
        for bad in (p("a,off"), p("a,alone"), p("a,driven", driver="gone")):
            self.assertEqual(list(H.unproven(bad, on, Kernel, [])), ["h:0"])

    def test_handles_are_tested(self):
        need = {"a:out": {"contract": "mship.a", "cases": ["out:"]}, "a:in": {"contract": "mship.a", "cases": ["in:"]}, "b:0": {"contract": "mship.b"}}
        now = {"boot": "b1", "system": "s1"}
        row = lambda case, result="pass", c="a", **k: dict({"class": c, "level": "data", "case": case, "own": True, "result": result, "at": 9, "boot": "b1", "system": "s1"}, **k)
        r = lambda *rows, h=("a:out",): H.untested(need, h, {"cases": list(rows)}, now)
        self.assertEqual(r(row("out: tone"), row("in: voice", "fail"), row("a:in: published", "fail")), {})
        self.assertIn("failed: in: voice", r(row("out: tone"), row("in: voice", "fail"), h=["a:in"])["a:in"])
        self.assertIn("failed: devices", r(row("out: tone"), row("devices", "fail"))["a:out"])
        for bad, why in (((), "never"), ((row("in: voice"),), "never"), ((row("out: tone", boot="b0"),), "another build"), ((row("out: tone", system="s0"),), "another build"),
                         ((row("out: tone", "not_here"),), "didn't find"), ((row("out: tone"), row("x", "not_run", at=0)), "not tested"),
                         ((row("out: tone"), row("call", "manual")), "by a person"), ((row("slot", own=False),), "nothing went through")):
            self.assertIn(why, r(*bad)["a:out"])
        self.assertEqual(r(row("out: tone"), row("call", "manual", confirmed=5)), {})
        self.assertEqual(r(row("host", c="b", level="host"), row("data", c="b"), h=["b:0"]), {})

    def test_known_gaps(self):
        """What device.json gives a reason for may be missing; no answer, or a bare no, stops the build"""
        self.put("handles.json", json.dumps({"a:0": {"contract": "mship.a", "hardware": "audio"}, "t:0": {"contract": "mship.t"}}))
        self.put("devices/p/port.json", '{"soc": "S1"}')
        self.put("devices/p/handles.json", '{"t:0": {"driver": "x"}}')

        def check(hardware, what="check"):
            self.put("devices/p/rootfs/etc/mothership/device.json", json.dumps({"hardware": hardware}))
            r = subprocess.run([sys.executable, "-B", H.__file__, what, self.d, "p"], capture_output=True, text=True,
                               env={k: v for k, v in os.environ.items() if not k.startswith("MSHIP_")})
            return r.returncode, r.stderr
        for bad in ({}, {"audio": False}, {"audio": " "}, {"audio": True}):  # the last: nothing provides it
            self.assertEqual(check(bad)[0], 1, bad)
        self.assertEqual(check({"audio": "no sound yet"}), (0, ""))
        self.assertIn("a:0: no sound yet", check({"audio": "no sound yet"}, "warn")[1])

    def test_stamps(self):
        its = "yocto/meta-mothership/recipes-bsp/boot-image/files/boot.its"
        for f in ("kernel/sources.lock.json", "kernel/README.md", "crates/x/src/a.rs", "crates/mship-dev/src/a.rs", "crates/mship-init/m.rs", its,
                  "devices/p/boot/a.dts", "devices/p/boot/bd-address", "devices/p/kernel/patches/1.patch", "devices/q/kernel/patches/1.patch", "devices/p/kernel-work/huge.c",
                  "devices/p/rootfs/etc/x", "devices/q/rootfs/etc/x", "el2/s2-EL2/a.c", "el2/s2-EL2/README.md", "el2/s2-EL2/.git", "el2-contract.json", "Cargo.lock", "host-layout.json", "README.md"):
            self.put(f, f)
        self.put("devices/p/port.json", '{"soc": "S1"}')
        self.put("devices/q/port.json", '{"soc": "S2"}')
        s = lambda: {(d, k): v for d in "pq" for k, v in H.stamp(self.d, d).items()}
        first = s()
        shared = ["crates/mship-init/m.rs", "kernel/sources.lock.json", its]
        self.assertEqual(H.boot_inputs(self.d, "p"), sorted(shared + ["devices/p/boot/a.dts", "devices/p/kernel/patches/1.patch", "devices/p/port.json"]))
        self.assertEqual(H.boot_inputs(self.d, "q"), sorted(shared + ["devices/q/kernel/patches/1.patch", "devices/q/port.json", "el2-contract.json", "el2/s2-EL2/a.c"]))
        self.assertEqual(H.inputs(self.d, "p", H.SYSTEM), ["Cargo.lock", "crates/mship-init/m.rs", "crates/x/src/a.rs", "devices/p/rootfs/etc/x", "host-layout.json"])
        p, q, both = [("p", "boot")], [("q", "boot")], [("p", "boot"), ("q", "boot")]
        for f, changed in (("kernel/README.md", []), ("devices/q/rootfs/etc/x", [("q", "system")]), ("crates/mship-dev/src/a.rs", []), ("devices/p/boot/a.dts", p),
                           ("crates/x/src/a.rs", [("p", "system"), ("q", "system")]), ("devices/q/kernel/patches/1.patch", q), ("el2/s2-EL2/a.c", q), ("el2/s2-EL2/README.md", []),
                           ("el2-contract.json", q), (its, both), ("kernel/sources.lock.json", both)):
            self.put(f, "changed")
            now = s()
            self.assertEqual([k for k in now if now[k] != first[k]], changed, f)
            first = now

    def test_copied_patches(self):
        """A patch two phones need is in both folders: the copies are the same"""
        top, seen = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../.."), {}
        for p in sorted(glob.glob(top + "/devices/*/kernel/patches/*")):
            with open(p, "rb") as f:
                text = f.read()
            other, first = seen.setdefault(os.path.basename(p), (p, text))
            self.assertTrue(text == first, "%s and %s differ: one patch for two phones" % (os.path.relpath(other, top), os.path.relpath(p, top)))

    def test_the_devices_lists(self):
        top = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..")
        need = H.load(top + "/handles.json")
        for c in os.listdir(top + "/docs/contracts") if os.path.isdir(top + "/docs/contracts") else []:
            # power: what the VMs and mothershipd agree on, no part of the phone
            if c.startswith("mship.") and c != "mship.power-1.md":
                self.assertIn(c.rsplit("-", 1)[0], {r["contract"] for r in need.values()})
        for d in os.listdir(top + "/devices"):
            if os.path.exists("%s/devices/%s/port.json" % (top, d)):
                dev, etc = "%s/devices/%s" % (top, d), "%s/devices/%s/rootfs/etc/mothership/" % (top, d)
                provided, hardware = H.load(dev + "/handles.json"), H.load(etc + "device.json")["hardware"]
                self.assertEqual(H.mistakes(need, provided, []), [])
                self.assertEqual(H.unsaid(need, hardware, H.load(etc + "device.json").get("wake", {})), [], d)
                gone = H.missing(need, provided, hardware, lambda n: os.path.exists(etc + n))
                self.assertEqual(set(gone), set(H.known(need, hardware)), d)
                self.assertNotIn("handles", H.load_optional(dev + "/yocto/known-gaps.json"))

    LAYOUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../host-layout.json")

    def layout(self):
        with open(self.LAYOUT) as f:
            return T.port_layout(T.Tree(self.d + "/system"), T.Tree(self.d + "/port"), json.load(f))

    def test_a_port_cannot_change_the_system(self):
        self.put("system/usr/lib/systemd/system/mship-x.service", "[Service]\nExecStart=/x\n")
        self.put("system/etc/bluetooth/main.conf")
        self.put("system/usr/bin/x")
        ok = {"etc/mothership/device.json": "{}", "usr/lib/firmware/a/b.bin": "", "etc/systemd/system/own.service": "[Service]\nExecStart=/y\n",
              "etc/systemd/system/multi-user.target.wants/own.service": "", "usr/local/lib/mothership/own": "", "etc/udev/rules.d/71-own.rules": "",
              "etc/systemd/system/mship-x.service.d/order.conf": "# why\n[Unit]\nAfter=own.service \\\n  b.service\nConditionPathExists=/y\n",
              "etc/systemd/system/own.service.d/x.conf": "[Service]\nExecStart=/z\n"}
        for p, t in ok.items():
            self.put("port/" + p, t)
        self.assertEqual(self.layout(), [])
        for p, t, why in (("etc/fstab", "", "mship-init mounts"), ("usr/bin/x", "", "replaces"), ("etc/bluetooth/main.conf", "", "replaces"),
                          ("etc/systemd/system/mship-x.service", "", "replaces"), ("opt/x", "", "no place"), ("lib/firmware/x", "", "no place"),
                          ("etc/mothership/power.json", "{}", "owner"), ("etc/passwd", "", "no place"), ("etc/udev/udev.conf", "", "no place"),
                          ("etc/systemd/system/mship-x.service.d/env.conf", "[Service]\nEnvironment=A=1\n", "Environment changes")):
            self.put("port/" + p, t)
            r = self.layout()
            self.assertEqual(len(r), 1, r)
            self.assertIn(why, r[0])
            self.assertTrue(r[0].startswith("/" + p))
            os.remove(self.d + "/port/" + p)

    def test_the_ports_as_they_stand(self):
        """Their rootfs over the units of dist/rootfs (which the images have in /usr/lib)"""
        top = os.path.join(os.path.dirname(self.LAYOUT))
        shutil.copytree(top + "/dist/rootfs", self.d + "/system")
        os.makedirs(self.d + "/system/usr/lib/systemd", exist_ok=True)
        os.rename(self.d + "/system/etc/systemd/system", self.d + "/system/usr/lib/systemd/system")
        for d in glob.glob(top + "/devices/*/rootfs"):
            shutil.rmtree(self.d + "/port", ignore_errors=True)
            shutil.copytree(d, self.d + "/port", symlinks=True)
            self.assertEqual(self.layout(), [], d)

    def test_one_system_for_every_phone(self):
        r = self.d + "/record.json"
        self.assertEqual(T.same_system(r, "s1", "a", "11"), [])
        self.assertEqual(T.same_system(r, "s1", "b", "11"), [])
        self.assertEqual(T.same_system(r, "s1", "b", "22"), ["a"])
        # other sources: only what was made of them counts
        self.assertEqual(T.same_system(r, "s2", "b", "33"), [])
        self.assertEqual(T.same_system(r, "s2", "a", "33"), [])

    def test_the_shared_sources(self):
        for f in ("Cargo.lock", "host-layout.json", "crates/x/src/a.rs", "dist/a", "yocto/layers.lock", "yocto/meta-mothership/r.bb", "yocto/tests/t.py", "devices/p/rootfs/etc/x"):
            self.put(f, f)
        first = H.shared_sources(self.d)
        for f, same in (("devices/p/rootfs/etc/x", True), ("yocto/tests/t.py", True), ("host-layout.json", False), ("yocto/meta-mothership/r.bb", False), ("dist/a", False)):
            self.put(f, "changed")
            now = H.shared_sources(self.d)
            self.assertEqual(now == first, same, f)
            first = now

    def test_programs_of_the_sources(self):
        rs = 'pub const PROGRAMS: &[&str] = &[\n    "ip", "iw",\n    "tar",\n];\npub const HARDWARE_PROGRAMS: &[(&str, &str)] = &[("cam", "cameras")];'
        self.put("system/usr/sbin/ip")
        self.put("system/usr/bin/tar")
        self.assertEqual(T.started_by_us(self.tree(), rs, {"cameras": "not ported"}), ["mothershipOS starts iw, which is missing"])
        self.assertIn("mothershipOS starts cam, which is missing", T.started_by_us(self.tree(), rs, {"cameras": True}))
        # the list as it stands can be read
        with open(os.path.dirname(self.LAYOUT) + "/crates/mship-core/src/programs.rs") as f:
            self.assertGreater(len(T.started_by_us(T.Tree(self.d + "/none"), f.read(), {})), 50)

    def modules(self):
        m = "initramfs/lib/modules/6/"
        self.put(m + "modules.dep", "kernel/a/foo-drv.ko.zst: kernel/b/dep.ko.zst\nkernel/b/dep.ko.zst:\n")
        self.put(m + "modules.builtin", "kernel/c/core.ko\n")
        self.put(m + "modules.alias", "alias of:N*T*Cacme,fooC* foo_drv\nalias of:N*T*Cacme,foo foo_drv\n")
        self.put(m + "modules.builtin.modinfo", b"core.alias=of:N*T*Cacme,core\0core.license=GPL\0")
        return T.Modules(self.d + "/initramfs")

    def test_empty_module_index(self):
        m = "initramfs/lib/modules/6/"
        for f in ("modules.dep", "modules.builtin", "modules.alias", "modules.builtin.modinfo"):
            self.put(m + f)
        self.assertFalse(T.Modules(self.d + "/initramfs").has("foo"))
        self.put(m + "kernel/a/foo.ko.zst")
        with self.assertRaisesRegex(ValueError, "modules.dep is empty"):
            T.Modules(self.d + "/initramfs")

    def test_device_tree(self):
        if not shutil.which("dtc"):
            self.skipTest("no dtc")
        dts = b"""/dts-v1/; / { compatible = "acme,phone"; soc { compatible = "simple-bus";
            a { compatible = "acme,foo"; firmware-name = "acme/a.mbn"; }; b { compatible = "acme,core"; }; c { compatible = "acme,none"; };
            d { compatible = "acme,off"; status = "disabled"; e { compatible = "acme,child"; }; }; f { compatible = "acme,known"; }; }; };"""
        blob = subprocess.run(["dtc", "-q", "-I", "dts", "-O", "dtb"], input=dts, capture_output=True, check=True).stdout
        nodes = T.fdt(blob)
        out, stale = T.device_tree(nodes, self.modules(), ["simple-bus"], {"acme,known": "why", "acme,old": "why"})
        self.assertEqual(out, ["/soc/c (acme,none): enabled in the device tree, and no driver in this kernel takes it"])
        self.assertEqual(stale, ["acme,old"])
        ini = T.Tree(self.d + "/initramfs")
        self.assertEqual(len(T.firmware(nodes, self.tree(), ini, {})[0]), 1)
        # a split image: two of its three parts have contents
        phdr = lambda n: struct.pack("<8I", 1, 0, 0, 0, n, n, 0, 0)
        self.put("port/usr/lib/firmware/acme/a.mdt", b"\x7fELF\x01\x01".ljust(28, b"\0") + struct.pack("<I", 52) + bytes(10) + struct.pack("<HH", 32, 3) + bytes(6) + phdr(9) + phdr(0) + phdr(9))
        self.put("port/usr/lib/firmware/acme/a.b00")
        self.assertEqual(T.firmware(nodes, self.tree(), ini, {})[0], ["/soc/a: firmware acme/a.mbn: its part acme/a.b02 is missing"])
        self.put("port/usr/lib/firmware/acme/a.b02")
        self.assertEqual(T.firmware(nodes, self.tree(), ini, {})[0], [])
        named = [("/soc/x", {"acme,cal": b"acme/cal.bin\0", "label": b"front/left\0"})]
        self.assertEqual(T.firmware(named, self.tree(), ini, {})[0], ["/soc/x: wants the firmware acme/cal.bin, which is missing"])

    def test_firmware_from_the_phones_own_partitions(self):
        nodes, ini = [("/fp", {"firmware-name": b"cmn.mdt\0app.mdt\0"})], T.Tree(self.d + "/initramfs")
        self.assertEqual(len(T.firmware(nodes, self.tree(), ini, {})[0]), 2)
        self.put("port/etc/mothership/reader.json", '{"firmware": {"cmn.mdt": {"partition": "cmn_a"}}}')
        # said, but nothing fetches it
        self.assertEqual(len(T.firmware(nodes, self.tree(), ini, {})[0]), 2)
        self.put("port/etc/systemd/system/own.service", "[Service]\nExecStartPre=/usr/local/sbin/mship-reader firmware\nExecStart=/x\n")
        self.assertEqual(T.firmware(nodes, self.tree(), ini, {})[0], ["/fp: wants the firmware app.mdt, which is missing"])

    def test_core_list_follows_the_options(self):
        text = "# c\nsimple-bus\nacme,gpu CONFIG_GPU  # no alias\nacme,tbu CONFIG_TBU\n"
        self.assertEqual(T.core_list(text, "CONFIG_GPU=m\n# CONFIG_TBU is not set\nCONFIG_TBUX=y\n"), ["simple-bus", "acme,gpu"])

    def test_bluetooth_firmware_prefix(self):
        self.put("port/usr/lib/firmware/qca/acme/nv.bin")
        ini = T.Tree(self.d + "/initramfs")
        fw = b"acme/nv.bin\0"
        self.assertEqual(T.firmware([("/bt", {"compatible": b"qcom,wcn3990-bt\0", "firmware-name": fw})], self.tree(), ini, {})[0], [])
        self.assertEqual(len(T.firmware([("/x", {"compatible": b"acme,x\0", "firmware-name": fw})], self.tree(), ini, {})[0]), 1)

    def test_firmware_of_the_initramfs_is_in_the_images_too(self):
        self.put("initramfs/lib/firmware/qcom/gpu.fw")
        self.put("initramfs/lib/firmware/qcom/zap.b00")
        self.put("port/usr/lib/firmware/qcom/zap.b00.zst")
        self.put("port/usr/lib/firmware/other.bin")
        kept = T.firmware_kept(self.tree(), T.Tree(self.d + "/initramfs"))
        self.assertEqual([k.split(":")[0] for k in kept], ["qcom/gpu.fw"])

    def test_camera_plugins(self):
        for n in ("libcamera", "coreelements"):
            self.put("system/usr/lib/gstreamer-1.0/libgst%s.so" % n)
        self.assertEqual([p.split(":")[0] for p in T.camera_plugins(self.tree())], ["/usr/lib/gstreamer-1.0/libgstvideo4linux2.so"])

    def test_camera_tuning(self):
        d, so = "port/usr/share/libcamera/ipa/simple/", "system/usr/lib/libcamera/ipa/ipa_soft_simple.so"
        yaml = "%YAML 1.1\n---\nversion: 1\nalgorithms:\n  - BlackLevel:\n      blackLevel: 4096\n  # - Gone:\n  - Ccm:\n      ccms:\n        - ct: 6500\n  - Adjust:\n...\n"
        self.assertEqual(T.camera_tuning(self.tree()), [])
        self.put(d + "a.yaml", yaml)
        self.assertEqual(len(T.camera_tuning(self.tree())), 1)
        built = "".join("\0N9libcamera3ipa16AlgorithmFactoryINS0_4soft10algorithms%d%sEEE\0" % (len(n), n) for n in ("BlackLevel", "Ccm", "%s"))
        self.put(so, built.replace("2%s", "3Lut"))
        self.assertEqual([p.split(": ")[1].split(" (")[0] for p in T.camera_tuning(self.tree())], ["this libcamera has no algorithm Adjust"])
        self.put(so, built.replace("2%s", "6Adjust"))
        self.assertEqual(T.camera_tuning(self.tree()), [])
        self.put(d + "b.yaml", "version: 1\n")
        self.assertEqual(len(T.camera_tuning(self.tree())), 1)

    def test_module_names(self):
        m = self.modules()
        self.put("port/etc/modules-load.d/x.conf", "# c\nfoo_drv\nfoo-drv\nnope\n")
        self.put("port/usr/local/lib/mothership/l", "#!/bin/sh\nfor m in dep gone; do modprobe $m; done\nmodprobe core; modprobe lost || exit 1\n")
        self.assertEqual(sorted(p.split("loads ")[1].split(",")[0] for p in T.module_names(self.tree(), m)), ["gone", "lost", "nope"])

    def test_kernel_config(self):
        c = kernel.merge("CONFIG_A=y\n# CONFIG_B is not set\nCONFIG_AB=m\n", kernel.entries("CONFIG_B=y\n# CONFIG_A is not set\nCONFIG_N=5\n"))
        self.assertEqual(sorted(c.splitlines()), ["# CONFIG_A is not set", "CONFIG_AB=m", "CONFIG_B=y", "CONFIG_N=5"])
        self.assertEqual(kernel.unmet(c, "# CONFIG_ZZ is not set\n# CONFIG_A is not set\nCONFIG_AB=y\n"), ["CONFIG_AB=y   (is: m)"])

    def test_devices_options(self):
        """The devices' kernel options, as they stand, don't contradict the shared ones"""
        top = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..")
        with open(top + "/kernel/configs/common.config") as f:
            common = f.read()
        self.assertEqual(len(kernel.contradictions(common, "CONFIG_KVM=m\n# CONFIG_DRM is not set\nCONFIG_TYPEC=y\n")), 2)
        for d in os.listdir(top + "/devices"):
            with open("%s/devices/%s/port.json" % (top, d)) as f:
                fragment = json.load(f)["kernel"]["fragment"]
            with open("%s/devices/%s/%s" % (top, d, fragment)) as f:
                self.assertEqual(kernel.contradictions(common, f.read()), [], d)


class CargoSources(unittest.TestCase):
    def test_every_file_the_crates_compile_in_is_copied(self):
        """include_str!/include_bytes! of a file outside crates/ and xtask/: mothershipos.inc has to copy it."""
        import re
        from pathlib import Path
        top = Path(__file__).resolve().parents[2]
        inc = (top / "yocto/meta-mothership/recipes-core/mothershipos/mothershipos.inc").read_text()
        copied = {top / f for f in re.findall(r"file://([^;\s]+);subdir=src", inc)}
        found = 0
        for rs in [*top.glob("crates/*/**/*.rs"), *top.glob("xtask/**/*.rs")]:
            for f in re.findall(r'include(?:_str|_bytes)?!\(\s*"([^"]+)"', rs.read_text()):
                f = (rs.parent / f).resolve()
                found += 1
                self.assertTrue(any(f.is_relative_to(c) for c in copied), f"{rs.relative_to(top)} compiles in {f.relative_to(top)}: add it to SRC_URI in mothershipos.inc")
        self.assertGreater(found, 3)


if __name__ == "__main__":
    unittest.main()
