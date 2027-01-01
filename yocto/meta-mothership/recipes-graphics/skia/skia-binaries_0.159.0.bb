SUMMARY = "Skia and its Rust bindings, built from pinned source for the touch UI (docs/skia.md)"
LICENSE = "BSD-3-Clause & MIT"
LIC_FILES_CHKSUM = "file://${UNPACKDIR}/skia-${SKIA_REV}/LICENSE;md5=822f02cc7736281816581cd064afbb1c \
                    file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"

# rust-skia/skia at the tag that [package.metadata] of the crate skia-bindings ${PV} names (m159.1)
SKIA_REV = "be6e1e7c0e0aa59be3cc8fd280ea479ce2c3f000"
SRC_URI = "https://codeload.github.com/rust-skia/skia/tar.gz/${SKIA_REV};downloadfilename=skia-${SKIA_REV}.tar.gz;name=skia \
           file://Cargo.toml;subdir=skia-smoke file://Cargo.lock;subdir=skia-smoke file://src;subdir=skia-smoke"
SRC_URI[skia.sha256sum] = "a480ba627fd08b151f9fcd17280473ad3300dd7e653153dc434e01fa7b32baa1"
S = "${UNPACKDIR}/skia-smoke"

CRATES_LOCK = "${THISDIR}/files/Cargo.lock"
inherit cargo cargo-lock-crates pkgconfig python3native features_check
REQUIRED_DISTRO_FEATURES = "opengl"
# no third-party source of Skia's DEPS: png, zlib and expat are the system's, the rest is switched off
DEPENDS = "clang-native gn-native ninja-native freetype fontconfig libpng zlib expat virtual/egl"

# The crate's build script configures and builds Skia from this folder, without network (SKIA_SOURCE_DIR).
# Skia's GN files need clang; it builds for the target with gcc's libstdc++ from the sysroot.
export SKIA_SOURCE_DIR = "${UNPACKDIR}/skia-${SKIA_REV}"
export SKIA_GN_COMMAND = "${STAGING_BINDIR_NATIVE}/gn"
export SKIA_NINJA_COMMAND = "${WORKDIR}/ninja-jobs"
export SKIA_GN_ARGS = 'skia_use_system_libpng=true skia_use_system_zlib=true skia_use_system_expat=true skia_use_wuffs=false ar="${TARGET_PREFIX}ar"'
export SDKTARGETSYSROOT = "${STAGING_DIR_TARGET}"
export CLANGCC = "clang --target=${TARGET_SYS} ${TUNE_CCARGS} -ffile-prefix-map=${WORKDIR}=/usr/src/debug/${PN}"
export CLANGCXX = "clang++ --target=${TARGET_SYS} ${TUNE_CCARGS} -ffile-prefix-map=${WORKDIR}=/usr/src/debug/${PN}"
export LIBCLANG_PATH = "${STAGING_LIBDIR_NATIVE}"
# what libskia.a needs beyond what the crate asks the linker for
RUSTFLAGS += "-C link-arg=-lpng16 -C link-arg=-lz -C link-arg=-lexpat"

do_compile:prepend() {
	printf '#!/bin/sh\nexec ninja %s "$@"\n' '${PARALLEL_MAKE}' > ${WORKDIR}/ninja-jobs
	chmod +x ${WORKDIR}/ninja-jobs
}

do_install() {
	# what the crate unpacks instead of a release's archive (SKIA_BINARIES_URL, mothership-skia.bbclass)
	out=$(dirname $(ls ${B}/target/${CARGO_TARGET_SUBDIR}/build/skia-bindings-*/out/skia/bindings.rs))
	rm -rf ${WORKDIR}/skia-binaries
	mkdir -p ${WORKDIR}/skia-binaries ${D}${datadir}/skia-binaries
	cp $out/libskia.a $out/libskia-bindings.a $out/bindings.rs ${WORKDIR}/skia-binaries/
	cp ${SKIA_SOURCE_DIR}/LICENSE ${WORKDIR}/skia-binaries/LICENSE_SKIA
	tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@${SOURCE_DATE_EPOCH} -C ${WORKDIR} \
		-czf ${D}${datadir}/skia-binaries/skia-binaries.tar.gz skia-binaries

	install -D -m 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/skia-smoke ${D}${bindir}/skia-smoke
	# for the log: what a program with Skia needs and how big it is
	${STRIP} -o ${WORKDIR}/smoke-stripped ${D}${bindir}/skia-smoke
	bbnote "skia-smoke stripped: $(stat -c %s ${WORKDIR}/smoke-stripped) bytes, libskia.a: $(stat -c %s $out/libskia.a) bytes"
	${READELF} -d ${WORKDIR}/smoke-stripped | grep NEEDED
}

# the program is a check of the link, and to try on a phone; no image has it
PACKAGES =+ "${PN}-smoke"
FILES:${PN}-smoke = "${bindir}/skia-smoke"
FILES:${PN} = "${datadir}/skia-binaries"
