SUMMARY = "The VMs' sound card (virtio-snd over vhost-user, ALSA), with mothershipOS's patches"
LICENSE = "Apache-2.0 | BSD-3-Clause"
LIC_FILES_CHKSUM = "file://LICENSE-APACHE;md5=3b83ef96387f14655fc854ddc3c6bd57"
CRATES_LOCK := "${THISDIR}/Cargo.lock"
inherit cargo cargo-lock-crates pkgconfig
DEPENDS = "alsa-lib clang-native"
SRC_URI = "crate://crates.io/vhost-device-sound/${PV};name=self"
S = "${CARGO_VENDORING_DIRECTORY}/vhost-device-sound-${PV}"
python () {
    import glob, json
    base = d.getVar('MOTHERSHIP_DIR') + '/host/vm-sound'
    for p in ('/source.json', '/patches'):  # the folder: a patch added or taken away
        bb.parse.mark_dependency(d, base + p)
    with open(base + '/source.json') as f:
        s = json.load(f)
    if s['version'] != d.getVar('PV'):
        bb.fatal("host/vm-sound/source.json has %s, the recipe %s" % (s['version'], d.getVar('PV')))
    d.setVarFlag('SRC_URI', 'self.sha256sum', s['sha256'])
    d.appendVar('SRC_URI', ' ' + ' '.join('file://' + p for p in sorted(glob.glob(base + '/patches/*.patch'))))
}
CARGO_BUILD_FLAGS += "--no-default-features --features alsa-backend"
export LIBCLANG_PATH = "${STAGING_LIBDIR_NATIVE}"
export BINDGEN_EXTRA_CLANG_ARGS = "--sysroot=${STAGING_DIR_HOST} --target=${TARGET_SYS}"
do_install() {
	install -D -m 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/vhost-device-sound ${D}${prefix}/local/bin/vhost-device-sound
}
FILES:${PN} = "${prefix}/local/bin"
