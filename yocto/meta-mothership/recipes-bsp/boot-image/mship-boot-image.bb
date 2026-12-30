SUMMARY = "The phone's boot image: kernel, device tree and an initramfs of mship-init, busybox, early firmware and the kernel's modules"
# MSHIP_BOOT (the target ./build was given): uboot: boot.itb, a FIT; el2: boot.img, an Android image whose first kernel takes EL2
LICENSE = "MIT & GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"

inherit deploy nopackages mothership-port

DEPENDS = "mship-init mship-busybox dtc-native u-boot-tools-native kmod-native"
do_compile[depends] += "virtual/kernel:do_deploy"
S = "${UNPACKDIR}"

python () {
    import json
    port = d.getVar('PORT_DIR')
    if not port:
        raise bb.parse.SkipRecipe("MACHINE has no mothershipOS port")
    uris = []
    for f in port_json(d, 'boot/initramfs.json')['firmware']:
        name = f['path'].replace('/', '_')
        if 'url' in f:
            uris.append("%s;name=%s;subdir=fw;downloadfilename=%s-%s;unpack=0" % (f['url'], name, f['sha256'][:12], name))
            d.setVarFlag('SRC_URI', name + '.sha256sum', f['sha256'])
        else:           # the phone's own, not in git
            uris.append("file://%s;subdir=fw;unpack=0" % port_file(d, f['local']))
    boot = port_json(d)['boot']
    d.appendVarFlag('do_compile', 'file-checksums', ' %s:True' % port_file(d, 'port.json'))
    if 'dts' in boot:
        uris += ["file://%s;subdir=boot" % port_file(d, f) for f in [boot['dts']] + (d.getVar('PORT_BOOT_INCLUDES') or '').split()]
        if os.path.exists(port + '/boot/bd-address'):
            uris.append("file://%s;subdir=boot" % port_file(d, 'boot/bd-address'))
    if d.getVar('MSHIP_BOOT') == 'el2':
        d.appendVarFlag('do_compile', 'depends', ' mship-el2-kernel:do_deploy mship-el2-stage1:do_deploy')
        d.appendVarFlag('do_compile', 'file-checksums', ' ${MOTHERSHIP_DIR}/el2-contract.json:True')
    else:
        uris.append("file://boot.its")
    d.setVar('SRC_URI', ' '.join(uris))
    d.setVar('BOOT_STAMP', port_stamp(d, 'boot'))
}
# what the board DTS /include/s (the port's layer names them)
PORT_BOOT_INCLUDES ?= ""

B = "${WORKDIR}/build"
do_compile[cleandirs] = "${B} ${B}/root ${B}/fit"
python do_compile() {
    import gzip, hashlib, json, re, shutil, subprocess, tarfile
    b, u, port = d.getVar('B'), d.getVar('UNPACKDIR'), d.getVar('PORT_DIR')
    stage, deploy = d.getVar('STAGING_DIR_HOST'), d.getVar('DEPLOY_DIR_IMAGE')
    boot, root, el2 = port_json(d)['boot'], b + '/root', d.getVar('MSHIP_BOOT') == 'el2'
    for x in ('bin', 'dev', 'proc', 'sys', 'tmp', 'usr/bin', 'lib/modules'):
        os.makedirs(root + '/' + x, exist_ok=True)
    shutil.copy(stage + '/usr/lib/mothership/mship-init', root + '/init')
    shutil.copy(stage + '/usr/lib/mothership/busybox', root + '/bin/busybox')
    os.chmod(root + '/init', 0o755)
    os.chmod(root + '/bin/busybox', 0o755)
    os.symlink('busybox', root + '/bin/sh')
    for f in port_json(d, 'boot/initramfs.json')['firmware']:
        name = f['path'].replace('/', '_')
        src = u + '/fw/%s-%s' % (f['sha256'][:12], name) if 'url' in f else u + '/fw' + port + '/' + f['local']
        with open(src, 'rb') as i:
            data = i.read()
        if hashlib.sha256(data).hexdigest() != f['sha256']:
            bb.fatal("%s: not the file boot/initramfs.json pins (SHA-256 differs)" % f['path'])
        os.makedirs(os.path.dirname(root + '/' + f['path']), exist_ok=True)
        with open(root + '/' + f['path'], 'wb') as o:
            o.write(data)
    with tarfile.open(deploy + '/modules-%s.tgz' % d.getVar('MACHINE')) as t:
        t.extractall(root, members=[m for m in t if not m.issym()], filter='data')
    releases = os.listdir(root + '/lib/modules')
    if len(releases) != 1:
        bb.fatal("one kernel release expected in the module archive, found %s" % releases)
    # the kernel class defers depmod to image time, but this initramfs is assembled here: generate
    # modules.dep/modules.alias now (kmod-native) for runtime modprobe and the image's module analysis
    subprocess.check_call(['depmod', '-b', root, releases[0]])
    initramfs = gzip.compress(mothership.bootimage.cpio(root, [('dev/console', 0o020600, (5, 1))]), 9, mtime=0)
    dtb = b + '/board.dtb'
    if 'dts' in boot:
        src = u + '/boot' + port + '/boot'
        dts = src + '/' + os.path.basename(boot['dts'])
        with open(dts) as f:
            text = f.read()
        # the phone's own Bluetooth address (boot/bd-address, not in git), least significant byte first
        hole = 'local-bd-address = [00 00 00 00 00 00];'
        if os.path.exists(src + '/bd-address'):
            with open(src + '/bd-address') as f:
                addr = f.read().strip()
            if not re.fullmatch(r'([0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}', addr):
                bb.fatal("boot/bd-address: not an address like 00:11:22:33:44:55")
            if hole not in text:
                bb.fatal("the board DTS has no `%s`" % hole)
            text = text.replace(hole, 'local-bd-address = [%s];' % ' '.join(reversed(addr.lower().split(':'))))
        else:
            bb.warn("no boot/bd-address in the port: Bluetooth gets no address of its own")
        subprocess.run(['dtc', '-q', '-I', 'dts', '-O', 'dtb', '-o', dtb], input=text.encode(), cwd=src, check=True)
    else:
        shutil.copy(deploy + '/' + os.path.basename(boot['dtb']), dtb)
    if el2:
        out, parts = b + '/boot.img', {}
        for n in ('Image', 'el2-stage1-kernel', 'el2-stage1-cmdline'):
            with open(deploy + '/' + n, 'rb') as f:
                parts[n] = f.read()
        with tarfile.open(deploy + '/el2-stage1-root.tar') as t:
            t.extractall(b + '/stage1', filter='data')
        # the stage-1 log's place comes first: autolaunch finds it at a fixed address
        initrd = mothership.bootimage.log_handoff() + initramfs
        try:
            image = mothership.bootimage.el2_image(b + '/stage1', parts['Image'], initrd, dtb, parts['el2-stage1-kernel'],
                parts['el2-stage1-cmdline'].decode().strip(), boot, mothership.bootimage.el2_layout(d.getVar('MOTHERSHIP_DIR')))
        except ValueError as e:
            bb.fatal(str(e))
        with open(out, 'wb') as f:
            f.write(image)
    else:
        out, fit = b + '/boot.itb', b + '/fit'
        mothership.bootimage.edit_dtb(dtb, boot.get('cmdline'))
        shutil.copy(u + '/boot.its', fit)
        shutil.copy(deploy + '/Image', fit)
        shutil.copy(dtb, fit)
        with open(fit + '/initramfs.cpio.gz', 'wb') as f:
            f.write(initramfs)
        subprocess.check_call(['mkimage', '-q', '-f', 'boot.its', out], cwd=fit)
    mothership.bootimage.check_size(out, int(boot['max_size']))
    # for `mship-dev deploy`: which kernel this is (the phone says its own in /proc/version)
    with open(out, 'rb') as f, open(out + '.json', 'w') as o:
        json.dump({'machine': d.getVar('MACHINE'), 'sha256': hashlib.file_digest(f, 'sha256').hexdigest(), 'stamp': d.getVar('BOOT_STAMP')}, o)
}
do_install[noexec] = "1"
do_deploy() {
	install -m 0644 ${B}/boot.* ${DEPLOYDIR}/
	install -m 0644 ${B}/board.dtb ${DEPLOYDIR}/mothership-board-${MACHINE}.dtb
	tar -C ${B}/root -czf ${DEPLOYDIR}/mothership-initramfs-${MACHINE}.tar.gz .
}
addtask deploy after do_compile before do_build
