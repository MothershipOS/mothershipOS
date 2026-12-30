# handles the phone may lack: named for one build (./build --ignore-handles), warned about every time
MSHIP_IGNORE_HANDLES ?= ""
# 1: a release, only with handles that passed their tests on the phone with these sources (./build --release)
MSHIP_RELEASE ?= ""
SUMMARY = "Everything to put on the phone, checked as a whole: boot, system and port, and flash.json"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"
inherit deploy nopackages mothership-port
# the target ./build was given; each has its own folder, and making one leaves the other's in place
MSHIP_TARGET = "${MACHINE}-${MSHIP_BOOT}"
SSTATE_MANFILEPREFIX .= "-${MSHIP_BOOT}"
do_compile[depends] += "mothership-system:do_image_complete mothership-port:do_deploy mship-boot-image:do_deploy virtual/kernel:do_shared_workdir zstd-native:do_populate_sysroot qemu-native:do_populate_sysroot"
S = "${UNPACKDIR}"
B = "${WORKDIR}/build"
SRC_URI = "file://dt-core.txt file://${MOTHERSHIP_DIR}/crates/mship-core/src/programs.rs;subdir=src"

python () {
    port = d.getVar('PORT_DIR')
    if not port:
        raise bb.parse.SkipRecipe("MACHINE has no mothershipOS port")
    d.setVar('STAMPS', port_stamp(d, 'boot') + ' ' + port_stamp(d, 'system'))
    d.appendVarFlag('do_compile', 'file-checksums', ' '.join(' %s:%s' % (port_file(d, f), os.path.exists(port_file(d, f))) for f in ('port.json', 'handles.json', 'handle-results.json', 'yocto/known-gaps.json')) + ' ${MOTHERSHIP_DIR}/handles.json:True ${MOTHERSHIP_DIR}/host-layout.json:True ${MOTHERSHIP_DIR}/crates/mship-system/src/device.conf.example:True')
}

do_compile[cleandirs] = "${B}"
python do_compile() {
    import hashlib, json, shutil, subprocess
    T, H, screen = mothership.tree, mothership.handles, mothership.screen
    b, m, deploy = d.getVar('B'), d.getVar('MACHINE'), d.getVar('DEPLOY_DIR_IMAGE')
    for name, f, z in (('system', 'mothership-system-%s.rootfs.tar.zst' % m, '--zstd'), ('port', 'mothership-port-%s.tar.gz' % m, '-z'), ('initramfs', 'mothership-initramfs-%s.tar.gz' % m, '-z')):
        os.makedirs(b + '/' + name)
        subprocess.check_call(['tar', '-C', b + '/' + name, z, '-xf', deploy + '/' + f, '--exclude=./dev/*', '--no-same-owner'])
    tree, initramfs, modules = T.Tree(b + '/system', b + '/port'), T.Tree(b + '/initramfs'), T.Modules(b + '/initramfs')
    # what is known to be missing, each with its reason: the port's list
    gaps = json.loads(port_read(d, 'yocto/known-gaps.json')) if os.path.exists(d.getVar('PORT_DIR') + '/yocto/known-gaps.json') else {}
    with open(deploy + '/mothership-board-%s.dtb' % m, 'rb') as f:
        nodes = T.fdt(f.read())
    with open(d.getVar('UNPACKDIR') + '/dt-core.txt') as f:
        text = f.read()
    with open(d.getVar('STAGING_KERNEL_BUILDDIR') + '/.config') as f:
        core = T.core_list(text, f.read())
    units = b + '/port/etc/systemd/system'
    ours = set(os.listdir(units)) if os.path.isdir(units) else set()
    dt, stale_dt = T.device_tree(nodes, modules, core, gaps.get('devices', {}))
    fw, stale_fw = T.firmware(nodes, tree, initramfs, gaps.get('firmware', {}))
    fw += T.firmware_kept(tree, initramfs)
    with open(d.getVar('UNPACKDIR') + '/src' + d.getVar('MOTHERSHIP_DIR') + '/crates/mship-core/src/programs.rs') as f:
        programs = f.read()
    required = H.load(d.getVar('MOTHERSHIP_DIR') + '/handles.json')
    provided = json.loads(port_read(d, 'handles.json')) if os.path.exists(d.getVar('PORT_DIR') + '/handles.json') else {}
    provided.pop('_doc', None)
    answers = T.port_answers(tree, {r.get('hardware') for r in required.values()})
    hardware = {} if answers else json.loads(tree.read('/etc/mothership/device.json')).get('hardware', {})
    known = H.known(required, hardware)
    ignore = H.names(d.getVar('MSHIP_IGNORE_HANDLES'))
    gone = H.missing(required, provided, hardware, lambda n: tree.exists('/etc/mothership/' + n))
    on = [T.strings(p.get('compatible', b'')) for _, p in T.enabled(nodes)]
    for h, why in H.unproven({h: p for h, p in provided.items() if h not in gone}, on, modules, core).items():
        gone[h] = why
    have = [h for h in required if h not in gone]
    gone, without_handles = H.split(gone, ignore + list(known))
    results = json.loads(port_read(d, 'handle-results.json')) if os.path.exists(d.getVar('PORT_DIR') + '/handle-results.json') else {}
    unsure, unsure_ignored = H.split(H.untested(required, have, results, dict(zip(('boot', 'system'), d.getVar('STAMPS').split()))), ignore)
    release = d.getVar('MSHIP_RELEASE') == '1'
    with open(b + '/ignored-handles.json', 'w') as f:
        json.dump({'missing': without_handles, 'untested': {**unsure, **unsure_ignored}}, f)
    with open(d.getVar('MOTHERSHIP_DIR') + '/host-layout.json') as f:
        layout = json.load(f)
    with open(d.getVar('MOTHERSHIP_DIR') + '/crates/mship-system/src/device.conf.example') as f:
        device_conf = f.read()
    found = {
        "layout": T.port_layout(T.Tree(b + '/system'), T.Tree(b + '/port'), layout),
        "the port's answers": answers,
        "handles": H.mistakes(required, provided, ignore) + ["%s: %s" % x for x in gone.items()],
        "handles tested on the phone": ["%s: %s" % x for x in unsure.items()] if release else [],
        "speaker protection": mothership.protection.mistakes(d.getVar('MOTHERSHIP_DIR'), os.path.basename(d.getVar('PORT_DIR')), provided),
        "programs": T.started_by_us(tree, programs, hardware),
        "libraries": T.libraries(tree),
        "services": T.units(tree, lambda u: u in ours or u.startswith(('mship', 'mothership', 'var-lib-mothership'))),
        "scripts": T.scripts(tree, '/usr/local/lib/mothership'),
        "the session": screen.session(tree, device_conf, screen.run_sway(b + '/system')),
        "icons": screen.icons(tree),
        "letters": screen.glyphs(tree, d.getVar('MOTHERSHIP_DIR') + '/crates'),
        "camera plugins": T.camera_plugins(tree),
        "camera tuning": T.camera_tuning(tree),
        "kernel modules": T.module_names(tree, modules),
        "devices without a driver": dt,
        "firmware": fw,
        "known-gaps.json": ["%s: no longer missing, take it off the list" % x for x in stale_dt + stale_fw],
    }
    report = "".join("%s: %s\n%s" % (k, "ok" if not v else "%d missing" % len(v), "".join("  - %s\n" % x for x in v)) for k, v in found.items())
    if unsure or unsure_ignored:
        report += "handles not shown to work: %d\n%s" % (len(unsure) + len(unsure_ignored), H.say({**unsure, **unsure_ignored}))
    if without_handles:
        report += "handles ignored for this build: %d\n%s" % (len(without_handles), H.say(without_handles))
    with open(b + '/check.txt', 'w') as f:
        f.write(report)
    n = sum(len(v) for v in found.values())
    if n:
        bb.fatal("%s: %d things are missing or wrong; no images made.\n%s%s" % (m, n, report, H.advice({**gone, **(unsure if release else {})}) if gone or (release and unsure) else ""))
    bb.plain("%s: checked\n%s" % (m, report))

    images = {'boot': 'boot.img' if d.getVar('MSHIP_BOOT') == 'el2' else 'boot.itb',
              'system': 'mothership-system-%s.rootfs.erofs-lz4hc' % m, 'port': 'mothership-port-%s.erofs' % m}
    flash = {'machine': m, 'target': d.getVar('MSHIP_TARGET'), 'name': port_json(d)['name'], 'release': d.getVar('DISTRO_VERSION'), 'stamps': dict(zip(('boot', 'system'), d.getVar('STAMPS').split())), 'images': {}, 'without': without_handles, 'untested': {**unsure, **unsure_ignored}, 'for_release': release}
    for k, f in images.items():
        p = os.path.realpath(deploy + '/' + f)
        with open(p, 'rb') as i:
            digest = hashlib.file_digest(i, 'sha256').hexdigest()
        out = f if k == 'boot' else k + '.erofs'
        shutil.copy(p, b + '/' + out)
        flash['images'][k] = {'file': out, 'bytes': os.path.getsize(p), 'sha256': digest}
    with open(b + '/flash.json', 'w') as f:
        json.dump(flash, f, indent=2)
}
# every build, also when nothing had to be made again
python do_report() {
    import json
    with open(d.getVar('B') + '/ignored-handles.json') as f:
        left = json.load(f)
    for k, what in (('missing', "are missing and ignored; VMs don't get them"), ('untested', "aren't shown to work")):
        if left[k]:
            bb.warn("%s: %d handles %s:\n%s" % (d.getVar('MACHINE'), len(left[k]), what, mothership.handles.say(left[k])))
    with open(d.getVar('B') + '/flash.json') as f:
        system = json.load(f)['images']['system']['sha256']
    others = mothership.tree.same_system(d.getVar('TOPDIR') + '/mothership-system.json', mothership.handles.shared_sources(d.getVar('MOTHERSHIP_DIR')), d.getVar('MACHINE'), system)
    if others:
        bb.fatal("system.erofs of %s is not the one of %s, made of the same sources: something of a phone got into the system. The two images:\n%s"
                 % (d.getVar('MACHINE'), ', '.join(others), '\n'.join('  %s/mothership-%s-*/system.erofs' % (os.path.join(d.getVar('TMPDIR'), 'deploy/images', m), m) for m in others + [d.getVar('MACHINE')])))
}
do_report[nostamp] = "1"
addtask report after do_compile before do_build
do_install[noexec] = "1"
do_deploy() {
	install -d ${DEPLOYDIR}/mothership-${MSHIP_TARGET}
	install -m 0644 ${B}/flash.json ${B}/check.txt ${B}/*.erofs ${B}/boot.* ${DEPLOYDIR}/mothership-${MSHIP_TARGET}/
}
addtask deploy after do_compile before do_build
