SUMMARY = "hexagonrpcd: the file server of a Qualcomm sensor DSP, with mothershipOS's patches; one file"
HOMEPAGE = "https://github.com/linux-msm/hexagonrpc"
LICENSE = "GPL-3.0-or-later"
LIC_FILES_CHKSUM = "file://COPYING;md5=1ebbd3e34237af26da5dc08a4e440464"
python () {
    import glob, json
    base = d.getVar('MOTHERSHIP_DIR') + '/host/hexagonrpc'
    for p in ('/source.json', '/patches'):  # the folder: a patch added or taken away
        bb.parse.mark_dependency(d, base + p)
    with open(base + '/source.json') as f:
        s = json.load(f)
    if s['version'] != d.getVar('PV'):
        bb.fatal("host/hexagonrpc/source.json has %s, the recipe %s" % (s['version'], d.getVar('PV')))
    d.setVar('SRC_URI', s['url'] + ';downloadfilename=hexagonrpc-%s.tar.gz ' % s['version'] + ' '.join('file://' + p for p in sorted(glob.glob(base + '/patches/*.patch'))))
    d.setVarFlag('SRC_URI', 'sha256sum', s['sha256'])
}
S = "${UNPACKDIR}/hexagonrpc-${PV}"
inherit meson pkgconfig
EXTRA_OEMESON = "--buildtype=release -Ddefault_library=static"
do_compile() {
	meson compile -C ${B} hexagonrpcd/hexagonrpcd
}
do_install() {
	install -D -m 0755 ${B}/hexagonrpcd/hexagonrpcd ${D}${prefix}/local/lib/mothership/hexagonrpcd
}
FILES:${PN} = "${prefix}/local/lib/mothership"
