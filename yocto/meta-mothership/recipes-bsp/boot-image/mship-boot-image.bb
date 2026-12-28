SUMMARY = "The phone's boot image: kernel, device tree and an initramfs of mship-init, busybox, early firmware and the kernel's modules"
LICENSE = "MIT & GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"

inherit deploy nopackages mothership-port

DEPENDS = "mship-init mship-busybox dtc-native u-boot-tools-native"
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
            uris.append("file://%s;subdir=fw" % port_file(d, f['local']))
    boot = port_json(d)['boot']
    if boot['format'] == 'fit':
        uris += ["file://%s;subdir=boot" % port_file(d, boot[k]) for k in ('its', 'dts')]
        uris += ["file://%s;subdir=boot" % port_file(d, f) for f in (d.getVar('PORT_BOOT_INCLUDES') or '').split()]
        if os.path.exists(port + '/boot/bd-address'):
            uris.append("file://%s;subdir=boot" % port_file(d, 'boot/bd-address'))
    d.setVar('SRC_URI', ' '.join(uris))
    # which built images do_deploy ships (src:dst under ${B}), and, for the el2 two-image flow, the
    # port/el2-layer recipes whose deploy artifacts (stage-1 kernel, autolaunch, optional splash) we nest in
    el2 = boot.get('el2')
    if el2:
        ext = boot['image'].rsplit('.', 1)[-1]
        pairs = ['boot.%s:boot.%s' % (ext, ext)]
        if el2.get('package') == 'separate':
            pairs.append('mothershipos.%s:mothershipos.%s' % (ext, ext))
        d.setVar('BOOT_DEPLOY_PAIRS', ' '.join(pairs))
        deps = ' '.join('%s:do_deploy' % p for p in (d.getVar('PORT_EL2_DEPENDS') or '').split())
        if deps:
            d.appendVarFlag('do_compile', 'depends', ' ' + deps)
        # the EL2 contract is a build input for el2 phones only (adding it for every phone would needlessly
        # invalidate a 1-image device like nio): a contract change then rebuilds this boot image
        d.appendVarFlag('do_compile', 'file-checksums', ' ${MOTHERSHIP_DIR}/el2-contract.json:True')
    else:
        d.setVar('BOOT_DEPLOY_PAIRS', '%s:%s' % (boot['image'], boot['image']))
}
# what the board DTS /include/s, for the FIT (the port's layer names them)
PORT_BOOT_INCLUDES ?= ""
# the el2-layer recipes (separate repo) that deploy the stage-1 bring-up kernel, autolaunch and splash
# for a two-image (boot.el2) device; nested into the boot image at do_compile. Empty = one-image device.
PORT_EL2_DEPENDS ?= ""

do_compile[cleandirs] = "${B}/root ${B}/fit"
B = "${WORKDIR}/build"
python do_compile() {
    import gzip, hashlib, json, re, shutil, subprocess, tarfile
    b, u, port = d.getVar('B'), d.getVar('UNPACKDIR'), d.getVar('PORT_DIR')
    stage, deploy = d.getVar('STAGING_DIR_HOST'), d.getVar('DEPLOY_DIR_IMAGE')
    boot, root = port_json(d)['boot'], b + '/root'
    for x in ('bin', 'dev', 'proc', 'sys', 'tmp', 'usr/bin', 'lib/modules'):
        os.makedirs(root + '/' + x, exist_ok=True)
    shutil.copy(stage + '/usr/lib/mothership/mship-init', root + '/init')
    shutil.copy(stage + '/usr/lib/mothership/busybox', root + '/bin/busybox')
    os.chmod(root + '/init', 0o755)
    os.chmod(root + '/bin/busybox', 0o755)
    os.symlink('busybox', root + '/bin/sh')
    # el2 two-image device: after stage-1's hand-off, mship-init animates the EL2 takeover with this
    # static aarch64 binary (crates/mship-init splash.rs EL2="/bin/el2") and skips the splash if it is
    # absent. Its name is boot.el2.splash if set, else the deploy convention mship-el2-splash-<machine>
    # (a PORT_EL2_DEPENDS recipe produces it); we copy it only when it exists, so a device that ships no
    # splash just goes without. The SLPI and other firmware the early start needs ride in via
    # boot/initramfs.json below (unchanged), so they stay in the initramfs on the el2 path too.
    if boot.get('el2'):
        splash = boot['el2'].get('splash') or 'mship-el2-splash-%s' % d.getVar('MACHINE')
        src = deploy + '/' + splash
        if boot['el2'].get('splash') or os.path.exists(src):
            pin = boot['el2'].get('sha256', {}).get(splash)
            if pin:
                with open(src, 'rb') as f:
                    got = hashlib.sha256(f.read()).hexdigest()
                if got != pin:
                    bb.fatal("%s: sha256 %s does not match boot.el2.sha256 %s (stale el2 splash?)" % (splash, got, pin))
            shutil.copy(src, root + '/bin/el2')
            os.chmod(root + '/bin/el2', 0o755)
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
    initramfs = gzip.compress(mothership.bootimage.cpio(root, [('dev/console', 0o020600, (5, 1))]), 9, mtime=0)
    with open(b + '/initramfs.cpio.gz', 'wb') as f:
        f.write(initramfs)
    out = b + '/' + boot['image']
    if boot['format'] == 'fit':
        fit, src = b + '/fit', u + '/boot' + port + '/boot'
        for f in os.listdir(src):
            shutil.copy(src + '/' + f, fit)
        shutil.copy(deploy + '/Image', fit + '/Image')
        shutil.copy(b + '/initramfs.cpio.gz', fit)
        dts = fit + '/' + os.path.basename(boot['dts'])
        # the phone's own Bluetooth address (boot/bd-address, not in git), least significant byte first
        hole = 'local-bd-address = [00 00 00 00 00 00];'
        with open(dts) as f:
            text = f.read()
        if os.path.exists(fit + '/bd-address'):
            with open(fit + '/bd-address') as f:
                addr = f.read().strip()
            if not re.fullmatch(r'([0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}', addr):
                bb.fatal("boot/bd-address: not an address like 00:11:22:33:44:55")
            if hole not in text:
                bb.fatal("the board DTS has no `%s`" % hole)
            text = text.replace(hole, 'local-bd-address = [%s];' % ' '.join(reversed(addr.lower().split(':'))))
            with open(dts, 'w') as f:
                f.write(text)
        else:
            bb.warn("no boot/bd-address in the port: Bluetooth gets no address of its own")
        subprocess.check_call(['dtc', '-q', '-I', 'dts', '-O', 'dtb', '-o', boot['dtb'], os.path.basename(dts)], cwd=fit)
        shutil.copy(fit + '/' + boot['dtb'], b + '/board.dtb')
        subprocess.check_call(['mkimage', '-q', '-f', os.path.basename(boot['its']), out], cwd=fit)
    elif boot['format'] == 'android' and not boot.get('el2'):
        shutil.copy(deploy + '/' + os.path.basename(boot['dtb']), b + '/board.dtb')
        with open(deploy + '/Image', 'rb') as i, open(b + '/board.dtb', 'rb') as t:
            kernel = gzip.compress(i.read(), 9, mtime=0) + t.read()
        with open(out, 'wb') as f:
            f.write(mothership.bootimage.android_v0(kernel, initramfs, boot))
    elif boot['format'] == 'android':
        # el2 two-image: nest the stage-2 payload (the kernel+dtb+initramfs this recipe assembles)
        # inside the port's stage-1 bring-up Android image; one flashable image comes out (boot.<ext>).
        el2, ext = boot['el2'], boot['image'].rsplit('.', 1)[-1]
        # the hand-over address comes from mothershipOS's EL2 contract (el2-contract.json); a port overrides
        # it in boot.el2 only if its RAM map forces it. The ABI (EL2, x0=dtb, entry=kernel_base) is the contract's.
        contract = mothership.bootimage.el2_contract(d.getVar('MOTHERSHIP_DIR'))
        kernel_base = int(str(contract['load']['kernel_base']), 0)
        dtb_base = int(str(contract['load']['dtb_base']), 0)
        initrd_base = el2.get('payload_base', contract['load']['initrd_base'])
        shutil.copy(deploy + '/' + os.path.basename(boot['dtb']), b + '/board.dtb')
        with open(b + '/board.dtb', 'rb') as t:
            board = t.read()
        with open(deploy + '/Image', 'rb') as i:
            image = i.read()      # the mothershipOS kernel, raw: the el2 stage jumps straight to it
        # the kernel is loaded at kernel_base and must not reach the dtb at dtb_base (its in-memory size
        # includes BSS, so the file size alone is not enough): fail early rather than corrupt the dtb.
        isz = mothership.bootimage.arm64_image_size(image)
        if isz and kernel_base + isz > dtb_base:
            bb.fatal("the stage-2 kernel needs %d bytes at %#x but the contract puts the dtb at %#x (only %d between): raise the el2 load layout" % (isz, kernel_base, dtb_base, dtb_base - kernel_base))
        if len(initramfs) > int(str(el2['payload_size']), 0):
            bb.fatal("initramfs is %d bytes, over the el2 payload window %s (boot.el2.payload_size)" % (len(initramfs), el2['payload_size']))
        dtb = mothership.bootimage.dtb_payload_edits(board, initrd_base, el2['payload_size'], el2.get('reserved', []), len(initramfs))
        # verify any el2 artifact the port pinned (boot.el2.sha256: {basename: hex}) so a stale/unexpected
        # binary (above all the untested stage-1 kernel) stops the build instead of shipping silently.
        pins = el2.get('sha256', {})
        def _pull(name):
            with open(deploy + '/' + name, 'rb') as f:
                data = f.read()
            if name in pins and hashlib.sha256(data).hexdigest() != pins[name]:
                bb.fatal("%s: sha256 %s does not match boot.el2.sha256 %s (stale el2 artifact?)" % (name, hashlib.sha256(data).hexdigest(), pins[name]))
            return data
        stage1 = _pull(el2['stage1_kernel'])
        autolaunch = _pull(el2['autolaunch'])
        out = b + '/boot.' + ext
        with open(out, 'wb') as f:
            f.write(mothership.bootimage.nest(stage1, image, initramfs, dtb, autolaunch))
        if el2.get('package') == 'separate':   # also the stage-2 on its own, as a plain 1-image boot
            kernel = gzip.compress(image, 9, mtime=0) + board
            with open(b + '/mothershipos.' + ext, 'wb') as f:
                f.write(mothership.bootimage.android_v0(kernel, initramfs, boot))
    else:
        bb.fatal("port.json boot.format %r: fit or android" % boot['format'])
    mothership.bootimage.check_size(out, int(boot['max_size']))
}
do_install[noexec] = "1"
# a one-image device ships its single boot image unchanged (src:dst = boot.image); an el2 device
# ships boot.<ext> and, when boot.el2.package is "separate", mothershipos.<ext> too (set in python() above)
do_deploy() {
	for pair in ${BOOT_DEPLOY_PAIRS}; do
		install -m 0644 ${B}/${pair%%:*} ${DEPLOYDIR}/${pair##*:}
	done
	install -m 0644 ${B}/board.dtb ${DEPLOYDIR}/mothership-board-${MACHINE}.dtb
	tar -C ${B}/root -czf ${DEPLOYDIR}/mothership-initramfs-${MACHINE}.tar.gz .
}
addtask deploy after do_compile before do_build
