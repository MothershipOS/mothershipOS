SUMMARY = "The device's host kernel: the one source (kernel/) with the device's patches and options"
SECTION = "kernel"

inherit kernel mothership-port
require linux-mothership-source.inc

python () {
    port = d.getVar('PORT_DIR')
    if not port:
        raise bb.parse.SkipRecipe("MACHINE has no mothershipOS port")
    # the device's modules outside the tree (port.json kernel.modules)
    modules = port_json(d)['kernel'].get('modules', [])
    d.setVar('PORT_MODULES', ' '.join(modules))
    kernel_source(d, [d.getVar('MOTHERSHIP_DIR') + '/kernel/configs/common.config', port_file(d, port_get(d, 'kernel/fragment'))],
                  [port_file(d, 'kernel/drivers/%s.c' % m) for m in modules] + [port_file(d, 'boot/splash.png')])
    # /proc/version says which sources the running phone booted
    d.setVar('BOOT_STAMP', port_stamp(d, 'boot'))
    dtb = port_json(d)['boot'].get('dtb', '')
    if '/' in dtb:      # an in-tree board DTB; else the port builds its own (boot.dts)
        d.setVar('KERNEL_DEVICETREE', dtb)
}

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
            shutil.copy('%s/port%s/kernel/drivers/%s.c' % (u, port, m), s + '/drivers/mothership-port/')
        with open(s + '/drivers/mothership-port/Makefile', 'w') as f:
            f.write(''.join('obj-m += %s.o\n' % m for m in mods))
        with open(s + '/drivers/Makefile', 'r+') as f:
            if 'mothership-port' not in f.read():
                f.write('obj-m += mothership-port/\n')
}
addtask port_sources after do_patch before do_configure
