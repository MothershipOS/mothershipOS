# The source of a kernel for the device: the stock kernel kernel/sources.lock.json pins, with the patches in the device's
# kernel/patches (none: the stock kernel), and its configuration. A recipe calls kernel_source() from its python () and
# builds with ${S} and ${B}.
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://COPYING;md5=6bc538ed5bd9a7fc9398086aedcd7e46"

PV = "${LINUX_VERSION}"
S = "${UNPACKDIR}/linux-${LINUX_VERSION}"

def kernel_source(d, configs, files=()):
    """configs: the fragments set on top of the arm64 defconfig, in this order; files: whatever else the recipe needs.
    Both are unpacked to ${UNPACKDIR}/port<their full path>"""
    import glob, json
    lock, patches = d.getVar('MOTHERSHIP_DIR') + '/kernel/sources.lock.json', d.getVar('PORT_DIR') + '/kernel/patches'
    # the folder: a patch added or taken away; each file's content is in the task's signature by itself
    for p in [lock, patches] + configs:
        bb.parse.mark_dependency(d, p)
    with open(lock) as f:
        src = json.load(f)['linux']
    d.setVar('LINUX_VERSION', src['version'])
    d.setVarFlag('SRC_URI', 'linux.sha256sum', src['sha256'])
    d.setVar('KERNEL_CONFIGS', ' '.join(configs))
    d.setVar('SRC_URI', ' '.join(["%s;name=linux" % src['url']]
                                 + ["file://%s" % p for p in sorted(glob.glob(patches + '/*.patch'))]
                                 + ["file://%s;subdir=port" % p for p in configs + list(files)]
                                 + [d.getVar('SRC_URI') or '']))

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
    bad = [l for t in texts[1:] for l in k.contradictions(texts[0], t)]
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
