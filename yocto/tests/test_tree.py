"""The image check finds what is missing: python3 -m unittest discover yocto/tests"""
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
from mothership import bootimage, handles as H, kernel, tree as T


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

    def test_scripts(self):
        self.put("system/bin/sh")
        self.put("system/usr/bin/cut")
        self.put("port/usr/local/lib/mothership/x", "#!/bin/sh\n# comment, words\nf() { cut -c1; }\nn=0; while [ $n -lt 3 ]; do sleep 1; done\nA=$(cut -b1 y | sha256sum)\nf \"it's a; b\"\n", 0o755)
        self.assertEqual([p.split(": ")[1] for p in T.scripts(self.tree(), "/usr/local/lib/mothership")],
                         ["runs sha256sum, which is missing", "runs sleep, which is missing"])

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
        self.put("port/etc/mothership/device.json", "{,}")
        self.assertIn("not JSON", T.port_answers(self.tree())[0])

    def test_handles(self):
        need = {"a:0": {"hardware": "audio", "config": "audio.json"}, "a:1": {"hardware": "audio"}, "g:0": {"hardware": "location"}, "t:0": {}, "k:0": {}}
        have = {"a:0": {"devices": ["x"]}, "a:1": {"devices": ["x"]}, "t:0": {"driver": "tt"}}
        gone = H.missing(need, have, {"audio": True}, lambda n: False)
        self.assertEqual(sorted(gone), ["a:0", "g:0", "k:0"])
        self.assertEqual(H.missing(need, have, {"audio": "no sound yet"}, lambda n: True)["a:1"], "no sound yet")
        self.assertEqual([sorted(x) for x in H.split(gone, H.names("a:*,k:0"))], [["g:0"], ["a:0", "k:0"]])
        self.assertEqual(H.split(gone, ["*"])[0], {})
        self.assertEqual(len(H.mistakes(need, {"zz:0": {}}, ["a:*", "mic"])), 2)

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

    def test_stamps(self):
        for f in ("kernel/patches/1.patch", "kernel/README.md", "crates/x/src/a.rs", "crates/mship-dev/src/a.rs", "crates/mship-init/m.rs", "devices/p/boot/a.dts",
                  "devices/p/boot/bd-address", "devices/p/kernel-work/huge.c", "devices/p/rootfs/etc/x", "devices/q/rootfs/etc/x", "Cargo.lock", "README.md"):
            self.put(f, f)
        s = lambda: H.stamp(self.d, "p")
        first = s()
        self.assertEqual(H.inputs(self.d, "p", H.BOOT), ["crates/mship-init/m.rs", "devices/p/boot/a.dts", "kernel/patches/1.patch"])
        self.assertEqual(H.inputs(self.d, "p", H.SYSTEM), ["Cargo.lock", "crates/mship-init/m.rs", "crates/x/src/a.rs", "devices/p/rootfs/etc/x"])
        for f, changed in (("kernel/README.md", []), ("devices/q/rootfs/etc/x", []), ("crates/mship-dev/src/a.rs", []), ("devices/p/boot/a.dts", ["boot"]), ("crates/x/src/a.rs", ["system"])):
            self.put(f, "changed")
            now = s()
            self.assertEqual([k for k in now if now[k] != first[k]], changed, f)
            first = now

    def test_the_devices_lists(self):
        top = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..")
        need = H.load(top + "/handles.json")
        for c in os.listdir(top + "/docs/contracts") if os.path.isdir(top + "/docs/contracts") else []:
            # power: the VMs' votes, no part of the phone
            if c.startswith("mship.") and c != "mship.power-1.md":
                self.assertIn(c.rsplit("-", 1)[0], {r["contract"] for r in need.values()})
        for d in os.listdir(top + "/devices"):
            if os.path.exists("%s/devices/%s/port.json" % (top, d)):
                self.assertEqual(H.mistakes(need, H.load("%s/devices/%s/handles.json" % (top, d)), []), [])

    def test_programs_of_the_sources(self):
        rs = 'pub const PROGRAMS: &[(&str, &str)] = &[\n ("ip", "iproute2"), ("cam", "libcamera-tools"),\n ("iw", "iw"), ("apt-get", "apt"), ("tar", "tar"),\n];\npub const HARDWARE_PACKAGES: &[(&str, &str)] = &[("libcamera-tools", "cameras")];'
        self.put("system/usr/sbin/ip")
        self.put("system/usr/bin/tar")
        self.assertEqual(T.started_by_us(self.tree(), rs, {"apt-get": "why", "tar": "why"}, {"cameras": "not ported"}),
                         ["mothershipOS starts iw, which is missing", "not-in-images.json: tar is in the images, take it off the list"])
        self.assertIn("mothershipOS starts cam, which is missing", T.started_by_us(self.tree(), rs, {}, {"cameras": True}))

    def modules(self):
        m = "initramfs/lib/modules/6/"
        self.put(m + "modules.dep", "kernel/a/foo-drv.ko.zst: kernel/b/dep.ko.zst\nkernel/b/dep.ko.zst:\n")
        self.put(m + "modules.builtin", "kernel/c/core.ko\n")
        self.put(m + "modules.alias", "alias of:N*T*Cacme,fooC* foo_drv\nalias of:N*T*Cacme,foo foo_drv\n")
        self.put(m + "modules.builtin.modinfo", b"core.alias=of:N*T*Cacme,core\0core.license=GPL\0")
        return T.Modules(self.d + "/initramfs")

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

    def test_core_list_follows_the_options(self):
        text = "# c\nsimple-bus\nacme,gpu CONFIG_GPU  # no alias\nacme,tbu CONFIG_TBU\n"
        self.assertEqual(T.core_list(text, "CONFIG_GPU=m\n# CONFIG_TBU is not set\nCONFIG_TBUX=y\n"), ["simple-bus", "acme,gpu"])

    def test_bluetooth_firmware_prefix(self):
        self.put("port/usr/lib/firmware/qca/acme/nv.bin")
        ini = T.Tree(self.d + "/initramfs")
        fw = b"acme/nv.bin\0"
        self.assertEqual(T.firmware([("/bt", {"compatible": b"qcom,wcn3990-bt\0", "firmware-name": fw})], self.tree(), ini, {})[0], [])
        self.assertEqual(len(T.firmware([("/x", {"compatible": b"acme,x\0", "firmware-name": fw})], self.tree(), ini, {})[0]), 1)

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

    def test_android_boot_image(self):
        boot = {"page_size": 4096, "base": "0x0", "kernel_offset": "0x8000", "ramdisk_offset": "0x1000000", "tags_offset": "0x100", "cmdline": "a=b"}
        i = bootimage.android_v0(b"K" * 5000, b"R" * 10, boot)
        self.assertEqual((i[:8], len(i), struct.unpack_from("<4I", i, 8)), (b"ANDROID!", 4096 * 4, (5000, 0x8000, 10, 0x1000000)))
        self.assertEqual((i[4096:4097], i[4096 * 3:4096 * 3 + 1], i[64:67]), (b"K", b"R", b"a=b"))

    def test_initramfs_unpacks(self):
        self.put("r/init", "x", 0o755)
        os.symlink("init", self.d + "/r/l")
        names = subprocess.run(["cpio", "-t", "--quiet"], input=bootimage.cpio(self.d + "/r"), capture_output=True, check=True).stdout.split()
        self.assertEqual(names, [b"init", b"l"])


def flash_boot_images(boot):
    """Which boot artifacts mothership-images records in flash.json, keyed by flash name -> deployed file name.
       A MIRROR of the boot_images selection in recipes-core/images/mothership-images.bb (kept in step with it):
       1 image (no boot.el2) ships the port's boot.image as before; 2 images (boot.el2) ship boot.<ext>, plus
       mothershipos.<ext> when el2.package is "separate". <ext> is the extension of boot.image."""
    ext = os.path.splitext(boot["image"])[1]
    el2 = boot.get("el2")
    if el2:
        out = {"boot": "boot" + ext}
        if el2.get("package") == "separate":
            out["mothershipos"] = "mothershipos" + ext
        return out
    return {"boot": boot["image"]}


class ElTwoFlag(unittest.TestCase):
    """The per-device el2 two-image flag: a port without boot.el2 (1 image) and one with it (2 images) both validate."""
    # the hand-over addresses (entry, load bases) come from mothershipOS's el2-contract.json, not per-device;
    # boot.el2 carries only packaging + the device RAM map, so payload_base is an optional override, not required.
    EL2_KEYS = ("stage1_kernel", "autolaunch", "payload_size", "package")

    def test_one_image_port_is_unchanged(self):
        # no boot.el2 -> exactly today's single boot image, named boot.<image-ext>
        self.assertEqual(flash_boot_images({"image": "nio-el2.itb"}), {"boot": "nio-el2.itb"})
        self.assertEqual(flash_boot_images({"image": "polaris-boot.img"}), {"boot": "polaris-boot.img"})

    def test_two_image_combined(self):
        boot = {"image": "polaris-boot.img", "el2": {"package": "combined", "stage1_kernel": "k.img"}}
        # combined nests stage-2 inside stage-1: still one flashable boot image
        self.assertEqual(flash_boot_images(boot), {"boot": "boot.img"})

    def test_two_image_separate(self):
        boot = {"image": "polaris-boot.img", "el2": {"package": "separate", "stage1_kernel": "k.img"}}
        self.assertEqual(flash_boot_images(boot), {"boot": "boot.img", "mothershipos": "mothershipos.img"})

    def test_contract_defines_the_entry_point(self):
        # mothershipOS owns the el2 entry point; the build reads the hand-over base from here, so pin the ABI.
        top = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..")
        c = bootimage.el2_contract(top)
        self.assertEqual(c["entry"]["exception_level"], 2)              # KVM needs EL2
        self.assertEqual(c["entry"]["pc"], "kernel_base")
        self.assertTrue(c["entry"]["registers"]["x0"].startswith("dtb_base"))
        for k in ("kernel_base", "dtb_base", "initrd_base"):
            self.assertEqual(int(c["load"][k], 0) % 0x1000, 0, k)      # page-aligned load addresses

    def test_el2_flag_is_well_formed(self):
        # synthetic el2 flag (as the contract defines it) and whatever each real device port.json now carries both
        # pass the same checks: boot.el2 is an object, names its two artifacts, and packages combined or separate.
        synthetic = {
            "stage1_kernel": "mship-el2-kernel-polaris.img", "autolaunch": "mship-el2-autolaunch-polaris",
            "payload_size": "0x3000000",
            "reserved": [{"name": "removed", "addr": "0x88f00000", "size": "0x1c00000"}], "package": "combined",
        }
        top = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..")
        boots = [("<synthetic>", {"image": "polaris-boot.img", "el2": synthetic})]
        for dev in sorted(os.listdir(top + "/devices")):
            pj = "%s/devices/%s/port.json" % (top, dev)
            if os.path.exists(pj):
                with open(pj) as f:
                    boots.append((dev, json.load(f)["boot"]))
        saw_el2 = False
        for who, boot in boots:
            plan = flash_boot_images(boot)          # the selection never raises and always ships a boot image
            self.assertIn("boot", plan, who)
            el2 = boot.get("el2")
            if el2 is None:                          # a 1-image device: exactly one boot artifact, no mothershipos
                self.assertEqual(list(plan), ["boot"], who)
                continue
            saw_el2 = True
            for k in self.EL2_KEYS:
                self.assertIn(k, el2, "%s: boot.el2 missing %s" % (who, k))
            self.assertIn(el2["package"], ("combined", "separate"), who)
            self.assertEqual("mothershipos" in plan, el2["package"] == "separate", who)
        self.assertTrue(saw_el2, "the synthetic el2 port alone should exercise the 2-image path")


if __name__ == "__main__":
    unittest.main()
