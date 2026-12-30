SUMMARY = "sway with the lease_output command (mothershipOS)"
HOMEPAGE = "https://github.com/swaywm/sway"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://LICENSE;md5=dfc67e5b1fa10ebb4b70eb0c0ca67bea"
DEPENDS = "wlroots-0.19 cairo gdk-pixbuf json-c libdrm libevdev libinput libxkbcommon pango libpcre2 pixman virtual/libgles2 wayland wayland-native wayland-protocols systemd"

python () {
    import json
    p = d.getVar('MOTHERSHIP_DIR') + '/host/sway/source.json'
    bb.parse.mark_dependency(d, p)
    with open(p) as f:
        s = json.load(f)['sway']
    d.setVar('SRC_URI', s['url'] + " file://${MOTHERSHIP_DIR}/host/sway/sway-patches/0001-sway-lease_output-command.patch")
    d.setVarFlag('SRC_URI', 'sha256sum', s['sha256'])
}
S = "${UNPACKDIR}/sway-${PV}"
inherit meson pkgconfig
EXTRA_OEMESON = "--buildtype=release -Dman-pages=disabled -Dwerror=false -Dsd-bus-provider=libsystemd -Dgdk-pixbuf=enabled -Ddefault-wallpaper=false -Dswaybar=false -Dswaynag=false -Dtray=disabled"
do_install:append() {
	# the only configuration is mothershipOS's (mship-sway.service); sway's own names a wallpaper and programs no image has
	rm -r ${D}${sysconfdir}/sway
	# the name mship-sway.service starts
	install -d ${D}${prefix}/local/bin
	ln -sr ${D}${bindir}/sway ${D}${prefix}/local/bin/sway-mship
}
FILES:${PN} += "${prefix}/local/bin ${datadir}"
