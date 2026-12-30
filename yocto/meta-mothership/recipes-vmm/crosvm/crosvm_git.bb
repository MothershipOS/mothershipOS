SUMMARY = "crosvm with mothershipOS's patches: the VMs' monitor"
LICENSE = "BSD-3-Clause"
LIC_FILES_CHKSUM = "file://LICENSE;md5=4777ca8ce9fd4f089e88af15fce91131"
# the lock file of the pinned revision (upstream's, unchanged; checked when the source is there)
CRATES_LOCK = "${THISDIR}/Cargo.lock"
CRATES_LOCK := "${CRATES_LOCK}"
inherit cargo cargo-lock-crates mothership-gpu-source pkgconfig
DEPENDS = "virglrenderer-mship minigbm-mship libcap libdrm libepoxy wayland wayland-native wayland-protocols protobuf-native clang-native"
COMPATIBLE_HOST = "aarch64.*-linux"

SRC_URI = "git://chromium.googlesource.com/chromiumos/platform/minijail;protocol=https;nobranch=1;name=minijail;destsuffix=${BP}/third_party/minijail"
SRCREV_minijail = "7845d89927a82dbdcdee6276837cd0978f69ba19"
S = "${UNPACKDIR}/${BP}"

# crates.io crates with our patches, changed where they were unpacked
python () {
    import glob
    base = d.getVar('MOTHERSHIP_DIR') + '/host/gpu/patches/'
    for c in ('rutabaga_gfx-0.1.80', 'virtio-media-0.0.8'):
        bb.parse.mark_dependency(d, base + c.rsplit('-', 1)[0])
        for p in sorted(glob.glob(base + c.rsplit('-', 1)[0] + '/*.patch')):
            d.appendVar('SRC_URI', ' file://%s;patchdir=${UNPACKDIR}/cargo_home/bitbake/%s' % (p, c))
    # crosvm takes minijail from its own third_party/, where it is unpacked: nothing to redirect for cargo
    post = (d.getVarFlag('do_configure', 'postfuncs') or '').split()
    d.setVarFlag('do_configure', 'postfuncs', ' '.join(f for f in post if f != 'cargo_common_do_patch_paths'))
}
# Yocto strips (and keeps the symbols apart)
export CARGO_PROFILE_RELEASE_STRIP = "false"
do_configure:prepend() {
	cmp ${CRATES_LOCK} ${S}/Cargo.lock || bbfatal "crosvm's Cargo.lock isn't the one beside the recipe: copy it from the new revision"
	rm -f ${S}/rust-toolchain*
}
CARGO_BUILD_FLAGS += "--bin crosvm --features gpu,virgl_renderer,wl-dmabuf,media"
export CROSVM_USE_SYSTEM_VIRGLRENDERER = "1"
export PKG_CONFIG_PATH = "${STAGING_DIR_HOST}${GPU_PREFIX}/minigbm/pkgconfig:${STAGING_DIR_HOST}${GPU_PREFIX}/lib/pkgconfig:${STAGING_DIR_HOST}${libdir}/pkgconfig:${STAGING_DIR_HOST}${datadir}/pkgconfig"
export LIBCLANG_PATH = "${STAGING_LIBDIR_NATIVE}"
export BINDGEN_EXTRA_CLANG_ARGS = "--sysroot=${STAGING_DIR_HOST} --target=${TARGET_SYS}"
# minigbm stays out of crosvm's dynamic symbols: virglrenderer in the same process uses Mesa's libgbm
RUSTFLAGS += "-C link-arg=-Wl,--exclude-libs,libgbm.a -C link-arg=-Wl,-rpath,${GPU_PREFIX}/lib"
do_install() {
	install -D -m 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/crosvm ${D}${GPU_PREFIX}/bin/crosvm
}
FILES:${PN} = "${GPU_PREFIX}/bin"
RDEPENDS:${PN} += "virglrenderer-mship"
# found by its RUNPATH, in the package named above
INSANE_SKIP:${PN} += "file-rdeps"
