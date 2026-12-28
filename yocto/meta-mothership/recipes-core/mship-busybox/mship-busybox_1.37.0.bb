SUMMARY = "busybox, one static file: the RAM host's shells and the dev link's telnet"
HOMEPAGE = "https://www.busybox.net"
LICENSE = "GPL-2.0-only & bzip2-1.0.6"
LIC_FILES_CHKSUM = "file://LICENSE;md5=de10de48642ab74318e893a61105afbb"
# the source and the security fixes of OpenEmbedded's busybox
FILESEXTRAPATHS:prepend := "${COREBASE}/meta/recipes-core/busybox/busybox:"
SRC_URI = "https://busybox.net/downloads/busybox-${PV}.tar.bz2;name=tarball \
           file://0001-depmod-Ignore-.debug-directories.patch \
           file://fail_on_no_media.patch \
           file://recognize_connmand.patch \
           file://busybox-cross-menuconfig.patch \
           file://makefile-libbb-race.patch \
           file://0001-testsuite-check-uudecode-before-using-it.patch \
           file://0001-testsuite-use-www.example.org-for-wget-test-cases.patch \
           file://0001-du-l-works-fix-to-use-145-instead-of-144.patch \
           file://0001-sysctl-ignore-EIO-of-stable_secret-below-proc-sys-ne.patch \
           file://0001-libbb-sockaddr2str-ensure-only-printable-characters-.patch \
           file://0002-nslookup-sanitize-all-printed-strings-with-printable.patch \
           file://busybox-1.36.1-no-cbq.patch \
           file://0001-cut-Fix-s-flag-to-omit-blank-lines.patch \
           file://0001-syslogd-fix-wrong-OPT_locallog-flag-detection.patch \
           file://0002-start-stop-daemon-fix-tests.patch \
           file://0003-start-stop-false.patch \
           file://0001-archival-disallow-path-traversals-CVE-2023-39810.patch \
           file://0001-hwclock-Check-for-SYS_settimeofday-before-calling-sy.patch \
           file://0001-busybox-Add-awk-gsub-erroneous-word-start-match-test.patch \
           file://CVE-2025-46394-01.patch \
           file://CVE-2025-46394-02.patch \
           file://CVE-2025-60876.patch \
           file://0001-busybox-fix-printf-ptest-failure-with-glibc-2.43.patch \
           file://0001-tar-strip-unsafe-hardlink-components-GNU-tar-does-th.patch \
           file://0002-tar-only-strip-unsafe-components-from-hardlinks-not-.patch \
           file://CVE-2024-58251.patch \
           file://CVE-2026-29004-01.patch \
           file://CVE-2026-29004-02.patch \
           file://CVE-2026-38754.patch \
           file://0001-lineedit-fix-printing-lines-during-tab-completion.patch \
           file://0002-lineedit-fix-left-over-print-to-stdout.patch \
           file://CVE-2026-136411.patch \
"
SRC_URI[tarball.sha256sum] = "3311dff32e746499f4df0d5df04d7eb396382d7e108bb9250e7b519b837043a4"
S = "${UNPACKDIR}/busybox-${PV}"
DEPENDS = "virtual/crypt"

EXTRA_OEMAKE = "ARCH=arm64 CROSS_COMPILE=${TARGET_PREFIX} CC='${CC}' SKIP_STRIP=y HOSTCC='${BUILD_CC}' EXTRA_CFLAGS='${CFLAGS}' EXTRA_LDFLAGS='${LDFLAGS}'"
do_configure() {
	oe_runmake defconfig
	# tc: needs kernel headers that are gone; the SHA instructions: x86 only, and don't build elsewhere
	sed -i -e 's/^# CONFIG_STATIC is not set/CONFIG_STATIC=y/' -e 's/^CONFIG_TC=y/# CONFIG_TC is not set/' \
		-e 's/^CONFIG_\(SHA1_HWACCEL\|SHA256_HWACCEL\)=y/# CONFIG_\1 is not set/' .config
	yes '' | oe_runmake oldconfig
	grep -q '^CONFIG_STATIC=y' .config || bbfatal "busybox: not static"
}
do_compile() {
	oe_runmake busybox
}
do_install() {
	install -D -m 0755 ${S}/busybox ${D}${prefix}/lib/mothership/busybox
	# the dev link's telnet (mship-telnet.service)
	install -d ${D}${prefix}/local/sbin
	ln -s ${prefix}/lib/mothership/busybox ${D}${prefix}/local/sbin/busybox
}
SYSROOT_DIRS += "${prefix}/lib/mothership"
FILES:${PN} = "${prefix}/lib/mothership ${prefix}/local/sbin"
INSANE_SKIP:${PN} += "ldflags"
