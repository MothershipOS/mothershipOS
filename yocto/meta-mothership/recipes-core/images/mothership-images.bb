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
    d.appendVarFlag('do_compile', 'file-checksums', ' '.join(' %s:%s' % (port_file(d, f), os.path.exists(port_file(d, f))) for f in ('port.json', 'yocto/known-gaps.json')))
}

do_compile[cleandirs] = "${B}"
python do_compile() {
    import hashlib, json, shutil, subprocess
    T = mothership.tree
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
    answers = T.port_answers(tree)
    hardware = {} if answers else json.loads(tree.read('/etc/mothership/device.json'))['hardware']
    found = {
        "the port's answers": answers,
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
    with open(b + '/check.txt', 'w') as f:
        f.write(report)
    n = sum(len(v) for v in found.values())
    if n:
        bb.fatal("%s: %d things are missing or wrong; no images made.\n%s" % (m, n, report))
    bb.plain("%s: checked\n%s" % (m, report))

    images = {'boot': port_json(d)['boot']['image'], 'system': 'mothership-system-%s.rootfs.erofs-lz4hc' % m, 'port': 'mothership-port-%s.erofs' % m}
    flash = {'machine': m, 'name': port_json(d)['name'], 'release': d.getVar('DISTRO_VERSION'), 'images': {}}
    for k, f in images.items():
        p = os.path.realpath(deploy + '/' + f)
        with open(p, 'rb') as i:
            digest = hashlib.file_digest(i, 'sha256').hexdigest()
        out = k + (os.path.splitext(f)[1] if k == 'boot' else '.erofs')
        shutil.copy(p, b + '/' + out)
        flash['images'][k] = {'file': out, 'bytes': os.path.getsize(p), 'sha256': digest}
    with open(b + '/flash.json', 'w') as f:
        json.dump(flash, f, indent=2)
}
do_install[noexec] = "1"
do_deploy() {
	install -d ${DEPLOYDIR}/mothership-${MACHINE}
	install -m 0644 ${B}/flash.json ${B}/check.txt ${B}/*.erofs ${B}/boot.* ${DEPLOYDIR}/mothership-${MACHINE}/
}
addtask deploy after do_compile before do_build
