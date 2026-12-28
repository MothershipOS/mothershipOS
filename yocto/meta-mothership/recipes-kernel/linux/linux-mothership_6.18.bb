SUMMARY = "The device's host kernel: mothershipOS's one source (kernel/: pinned LTS, patches), built with the device's options"
SECTION = "kernel"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://COPYING;md5=6bc538ed5bd9a7fc9398086aedcd7e46"

inherit kernel mothership-port

python () {
    import glob, json
    port = d.getVar('PORT_DIR')
    if not port:
        raise bb.parse.SkipRecipe("MACHINE has no mothershipOS port")
    kernel = d.getVar('MOTHERSHIP_DIR') + '/kernel'
    for f in ('sources.lock.json', 'patches'):
        bb.parse.mark_dependency(d, kernel + '/' + f)
    with open(kernel + '/sources.lock.json') as f:
        src = json.load(f)['linux']
    d.setVar('LINUX_VERSION', src['version'])
    # /proc/version says which sources the running phone booted
    d.setVar('BOOT_STAMP', port_stamp(d, 'boot'))
    uris = ["%s;name=linux" % src['url']]
    d.setVarFlag('SRC_URI', 'linux.sha256sum', src['sha256'])
    uris += ["file://%s" % p for p in sorted(glob.glob(kernel + '/patches/*.patch'))]
    uris.append("file://%s/configs/common.config;subdir=port" % kernel)
    # the device's modules outside the tree (port.json kernel.modules)
    modules = port_json(d)['kernel'].get('modules', [])
    uris += ["file://%s/drivers/%s.c;subdir=port" % (kernel, m) for m in modules]
    d.setVar('PORT_MODULES', ' '.join(modules))
    d.setVar('KERNEL_CONFIGS', '%s/configs/common.config %s/%s' % (kernel, port, port_get(d, 'kernel/fragment')))
    uris += ["file://%s;subdir=port" % port_file(d, f) for f in (port_get(d, 'kernel/fragment'), 'boot/splash.png')]
    d.setVar('SRC_URI', ' '.join(uris) + ' ' + (d.getVar('SRC_URI') or ''))
    dtb = port_json(d)['boot'].get('dtb', '')
    if '/' in dtb:      # an in-tree board DTB; else the port builds its own (boot.dts)
        d.setVar('KERNEL_DEVICETREE', dtb)
}

PV = "${LINUX_VERSION}"
S = "${UNPACKDIR}/linux-${LINUX_VERSION}"
DEPENDS += "zstd-native elfutils-native openssl-native"
# the release's name is the port's (CONFIG_LOCALVERSION)
KERNEL_LOCALVERSION = ""
KERNEL_VERSION_SANITY_SKIP = "1"
KERNEL_IMAGETYPES = "Image"
KERNEL_EXTRA_ARGS += "KBUILD_BUILD_USER=mship-${BOOT_STAMP} KBUILD_BUILD_HOST=mothership-build KBUILD_BUILD_VERSION=1"
KERNEL_DEBUG_TIMESTAMPS = "0"
INHIBIT_PACKAGE_STRIP = "1"

python do_port_sources() {
    """The boot logo and the port's own modules, into the source tree"""
    import shutil
    s, u = d.getVar('S'), d.getVar('UNPACKDIR')
    port = d.getVar('PORT_DIR')
    with open(u + '/port' + port + '/boot/splash.png', 'rb') as f:
        ppm = mothership.kernel.logo_ppm(f.read())
    with open(s + '/drivers/video/logo/logo_mothership_clut224.ppm', 'w') as f:
        f.write(ppm)
    mods = (d.getVar('PORT_MODULES') or '').split()
    if mods:
        os.makedirs(s + '/drivers/mothership-port', exist_ok=True)
        for m in mods:
            shutil.copy('%s/port%s/kernel/drivers/%s.c' % (u, d.getVar('MOTHERSHIP_DIR'), m), s + '/drivers/mothership-port/')
        with open(s + '/drivers/mothership-port/Makefile', 'w') as f:
            f.write(''.join('obj-m += %s.o\n' % m for m in mods))
        with open(s + '/drivers/Makefile', 'r+') as f:
            if 'mothership-port' not in f.read():
                f.write('obj-m += mothership-port/\n')
}
addtask port_sources after do_patch before do_configure

do_configure() {
	oe_runmake -C ${S} O=${B} defconfig
}
python do_merge_config() {
    b, u = d.getVar('B'), d.getVar('UNPACKDIR') + '/port'
    k = mothership.kernel
    with open(d.getVar('S') + '/arch/arm64/Kconfig.platforms') as f:
        changes = k.other_platforms(f.read())
    texts = []
    for p in d.getVar('KERNEL_CONFIGS').split():
        with open(u + p) as f:
            texts.append(f.read())
    bad = k.contradictions(*texts)
    if bad:
        bb.fatal("the device's kernel options contradict kernel/configs/common.config:\n" + "\n".join(bad))
    for t in texts:
        changes += k.entries(t)
    with open(b + '/.config') as f:
        merged = k.merge(f.read(), changes)
    with open(b + '/.config', 'w') as f:
        f.write(merged)
}
do_configure[postfuncs] += "do_merge_config do_resolve_config do_check_config"
do_resolve_config() {
	oe_runmake -C ${S} O=${B} olddefconfig
}
python do_check_config() {
    b, u = d.getVar('B'), d.getVar('UNPACKDIR') + '/port'
    with open(b + '/.config') as f:
        config = f.read()
    bad = []
    for p in d.getVar('KERNEL_CONFIGS').split():
        with open(u + p) as f:
            bad += ["  %s, asked for by %s" % (l, p) for l in mothership.kernel.unmet(config, f.read())]
    if bad:
        bb.fatal("the kernel's configuration lacks what was asked for:\n" + "\n".join(bad))
}
