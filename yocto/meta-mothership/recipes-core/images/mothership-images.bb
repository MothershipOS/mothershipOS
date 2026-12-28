# handles the phone may lack: named for one build (yocto/build.sh --ignore-handles), warned about every time
MSHIP_IGNORE_HANDLES ?= ""
# 1: a release, only with handles that passed their tests on the phone with these sources (yocto/build.sh --release)
MSHIP_RELEASE ?= ""
SUMMARY = "Everything to put on the phone, checked as a whole: boot, system and port, and flash.json"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"
inherit deploy nopackages mothership-port
do_compile[depends] += "mothership-system:do_image_complete mothership-port:do_deploy mship-boot-image:do_deploy virtual/kernel:do_shared_workdir zstd-native:do_populate_sysroot"
S = "${UNPACKDIR}"
B = "${WORKDIR}/build"
SRC_URI = "file://dt-core.txt file://not-in-images.json file://${MOTHERSHIP_DIR}/crates/mship-core/src/programs.rs;subdir=src"

python () {
    port = d.getVar('PORT_DIR')
    if not port:
        raise bb.parse.SkipRecipe("MACHINE has no mothershipOS port")
    d.setVar('STAMPS', port_stamp(d, 'boot') + ' ' + port_stamp(d, 'system'))
    d.appendVarFlag('do_compile', 'file-checksums', ' '.join(' %s:%s' % (port_file(d, f), os.path.exists(port_file(d, f))) for f in ('port.json', 'handles.json', 'handle-results.json', 'yocto/known-gaps.json')) + ' ${MOTHERSHIP_DIR}/handles.json:True')
}

do_compile[cleandirs] = "${B}"
python do_compile() {
    import hashlib, json, shutil, subprocess
    T, H = mothership.tree, mothership.handles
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
    with open(d.getVar('UNPACKDIR') + '/not-in-images.json') as f:
        without = json.load(f)
    with open(d.getVar('UNPACKDIR') + '/src' + d.getVar('MOTHERSHIP_DIR') + '/crates/mship-core/src/programs.rs') as f:
        programs = f.read()
    required = H.load(d.getVar('MOTHERSHIP_DIR') + '/handles.json')
    provided = json.loads(port_read(d, 'handles.json')) if os.path.exists(d.getVar('PORT_DIR') + '/handles.json') else {}
    provided.pop('_doc', None)
    answers = T.port_answers(tree, {r.get('hardware') for r in required.values()})
    hardware = {} if answers else json.loads(tree.read('/etc/mothership/device.json')).get('hardware', {})
    ignore = H.names(d.getVar('MSHIP_IGNORE_HANDLES'))
    gone = H.missing(required, provided, hardware, lambda n: tree.exists('/etc/mothership/' + n))
    on = [T.strings(p.get('compatible', b'')) for _, p in T.enabled(nodes)]
    for h, why in H.unproven({h: p for h, p in provided.items() if h not in gone}, on, modules, core).items():
        gone[h] = why
    have = [h for h in required if h not in gone]
    gone, without_handles = H.split(gone, ignore)
    results = json.loads(port_read(d, 'handle-results.json')) if os.path.exists(d.getVar('PORT_DIR') + '/handle-results.json') else {}
    unsure, unsure_ignored = H.split(H.untested(required, have, results, dict(zip(('boot', 'system'), d.getVar('STAMPS').split()))), ignore)
    release = d.getVar('MSHIP_RELEASE') == '1'
    with open(b + '/ignored-handles.json', 'w') as f:
        json.dump({'missing': without_handles, 'untested': {**unsure, **unsure_ignored}}, f)
    found = {
        "the port's answers": answers,
        "handles": H.mistakes(required, provided, ignore) + ["%s: %s" % x for x in gone.items()],
        "handles tested on the phone": ["%s: %s" % x for x in unsure.items()] if release else [],
        "programs": T.started_by_us(tree, programs, without, hardware),
        "libraries": T.libraries(tree),
        "services": T.units(tree, lambda u: u in ours or u.startswith(('mship', 'mothership', 'var-lib-mothership'))),
        "scripts": T.scripts(tree, '/usr/local/lib/mothership'),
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

    # the boot artifacts mship-boot-image deployed: a 1-image device (no boot.el2) ships boot.image as before;
    # a 2-image device (boot.el2 present) ships boot.<ext> (stage-1 bring-up with the stage-2 mothershipOS nested
    # in it, "combined"), plus mothershipos.<ext> as its own artifact when the port asks for "separate".
    boot = port_json(d)['boot']
    ext = os.path.splitext(boot['image'])[1]
    if boot.get('el2'):
        boot_images = {'boot': 'boot' + ext}
        if boot['el2'].get('package') == 'separate':
            boot_images['mothershipos'] = 'mothershipos' + ext
    else:
        boot_images = {'boot': boot['image']}
    images = {**boot_images, 'system': 'mothership-system-%s.rootfs.erofs-lz4hc' % m, 'port': 'mothership-port-%s.erofs' % m}
    flash = {'machine': m, 'name': port_json(d)['name'], 'release': d.getVar('DISTRO_VERSION'), 'images': {}, 'without': without_handles, 'untested': {**unsure, **unsure_ignored}, 'for_release': release}
    for k, f in images.items():
        p = os.path.realpath(deploy + '/' + f)
        with open(p, 'rb') as i:
            digest = hashlib.file_digest(i, 'sha256').hexdigest()
        out = k + (os.path.splitext(f)[1] if k in boot_images else '.erofs')
        shutil.copy(p, b + '/' + out)
        flash['images'][k] = {'file': out, 'bytes': os.path.getsize(p), 'sha256': digest}
    with open(b + '/flash.json', 'w') as f:
        json.dump(flash, f, indent=2)
}
# every build, also when nothing had to be made again
python do_warn_handles() {
    import json
    with open(d.getVar('B') + '/ignored-handles.json') as f:
        left = json.load(f)
    for k, what in (('missing', "are missing and ignored; VMs don't get them"), ('untested', "aren't shown to work")):
        if left[k]:
            bb.warn("%s: %d handles %s:\n%s" % (d.getVar('MACHINE'), len(left[k]), what, mothership.handles.say(left[k])))
}
do_warn_handles[nostamp] = "1"
addtask warn_handles after do_compile before do_build
do_install[noexec] = "1"
do_deploy() {
	install -d ${DEPLOYDIR}/mothership-${MACHINE}
	install -m 0644 ${B}/flash.json ${B}/check.txt ${B}/*.erofs ${B}/boot.* ${DEPLOYDIR}/mothership-${MACHINE}/
	# a 2-image "separate" device also ships the stage-2 mothershipOS as its own artifact; the glob
	# matches nothing for nio and for "combined", so guard with if/fi (a bare && would exit 1 under set -e)
	for f in ${B}/mothershipos.*; do
		if [ -e "$f" ]; then install -m 0644 "$f" ${DEPLOYDIR}/mothership-${MACHINE}/; fi
	done
}
addtask deploy after do_compile before do_build
