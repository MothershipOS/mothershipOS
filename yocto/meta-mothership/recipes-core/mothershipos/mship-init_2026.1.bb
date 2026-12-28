SUMMARY = "mship-init: /init of the boot image, static"
require mothershipos.inc

RUSTFLAGS += "-C target-feature=+crt-static"
CARGO_BUILD_FLAGS += "-p mship-init"
do_install() {
	install -D -m 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/mship-init ${D}${prefix}/lib/mothership/mship-init
	if ${READELF} -l ${D}${prefix}/lib/mothership/mship-init | grep -q INTERP; then
		bbfatal "mship-init: not static (the initramfs has no libraries)"
	fi
}
SYSROOT_DIRS += "${prefix}/lib/mothership"
FILES:${PN} = "${prefix}/lib/mothership"
