SUMMARY = "On-screen keyboard for wlroots compositors"
HOMEPAGE = "https://github.com/jjsullivan5196/wvkbd"
LICENSE = "GPL-3.0-only"
LIC_FILES_CHKSUM = "file://LICENSE;md5=1ebbd3e34237af26da5dc08a4e440464"
DEPENDS = "wayland wayland-native pango cairo libxkbcommon scdoc-native"
SRC_URI = "git://github.com/jjsullivan5196/wvkbd.git;protocol=https;nobranch=1"
SRCREV = "4ae78249f39e1c9ce67a939d338aab2ad1e3d919"
inherit pkgconfig
EXTRA_OEMAKE = "CC='${CC}' PREFIX=${prefix}"
CFLAGS += "-std=gnu99"
do_compile() {
	oe_runmake wvkbd-mobintl
}
do_install() {
	install -D -m 0755 wvkbd-mobintl ${D}${bindir}/wvkbd-mobintl
}
