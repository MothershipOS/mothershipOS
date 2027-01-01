SUMMARY = "mothershipOS: the host daemon, the device services, the shell and the VM launcher"
require mothershipos.inc
inherit systemd useradd features_check
# mship-home draws with Skia
inherit mothership-skia
REQUIRED_DISTRO_FEATURES = "wayland opengl systemd"

DEPENDS = "gtk4 libadwaita libdrm virtual/libgbm virtual/egl virtual/libgles2 wayland libxkbcommon udev dbus gdk-pixbuf glib-2.0-native"

SBIN = "mothershipd mship-system mship-audio mship-battery mship-bt-bridge mship-camera mship-fingerprint mship-gnss mship-modem mship-nfc \
        mship-net mship-sensors mship-usb mship-wifi-bridge"
BIN = "mship mship-shell mship-home mship-launch mship-presenter mship-inputd"
CARGO_BUILD_FLAGS += "${@' '.join('--bin ' + b for b in (d.getVar('SBIN') + ' ' + d.getVar('BIN')).split())}"

# the session's user, the VMs' too; kvm: /dev/kvm and /dev/vhost-vsock
USERADD_PACKAGES = "${PN}"
GROUPADD_PARAM:${PN} = "-r kvm; -r render; -r seat; -g 1000 mship"
USERADD_PARAM:${PN} = "-u 1000 -g mship -G video,render,input,audio,kvm,seat -m -s /bin/bash mship"

# every unit of dist/rootfs, as the vendor's (/usr/lib/systemd/system)
UNITS := "${@' '.join(sorted(f for f in os.listdir('${MOTHERSHIP_DIR}/dist/rootfs/etc/systemd/system') if not f.endswith('.d')))}"
SYSTEMD_SERVICE:${PN} = "${UNITS}"
python () {
    bb.parse.mark_dependency(d, d.getVar('MOTHERSHIP_DIR') + '/dist/rootfs/etc/systemd/system')  # a unit added or taken away
}

do_install() {
	for b in ${SBIN}; do install -D -m 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/$b ${D}${prefix}/local/sbin/$b; done
	for b in ${BIN}; do install -D -m 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/$b ${D}${prefix}/local/bin/$b; done
	cp -r --no-preserve=ownership ${S}/dist/rootfs/. ${D}/
	install -d ${D}${systemd_system_unitdir}
	mv ${D}${sysconfdir}/systemd/system/* ${D}${systemd_system_unitdir}/
	rmdir ${D}${sysconfdir}/systemd/system
	find ${D} -type d -exec chmod 0755 {} +
	find ${D}${sysconfdir} ${D}${systemd_system_unitdir} -type f -exec chmod 0644 {} +
	chmod 0755 ${D}${prefix}/lib/systemd/system-sleep/mothership
	install -d -o mship -g mship ${D}/home/mship
	# sound for the session user, from boot, without a login
	install -d ${D}${nonarch_libdir}/tmpfiles.d
	echo 'f /var/lib/systemd/linger/mship' > ${D}${nonarch_libdir}/tmpfiles.d/mothership-linger.conf
	install -D -m 0644 /dev/null ${D}${systemd_system_unitdir}/mship-sway.service.d/audio.conf
	printf '[Service]\nEnvironment=PIPEWIRE_RUNTIME_DIR=/run/user/1000\nEnvironment=PULSE_SERVER=unix:/run/user/1000/pulse/native\n' \
		> ${D}${systemd_system_unitdir}/mship-sway.service.d/audio.conf
	w=${D}${sysconfdir}/systemd/user
	install -d $w/sockets.target.wants $w/default.target.wants $w/pipewire.service.wants
	for u in pipewire pipewire-pulse; do
		ln -s ${systemd_user_unitdir}/$u.socket $w/sockets.target.wants/$u.socket
		ln -s ${systemd_user_unitdir}/$u.service $w/default.target.wants/$u.service
	done
	ln -s ${systemd_user_unitdir}/wireplumber.service $w/pipewire.service.wants/wireplumber.service
	ln -s ${systemd_user_unitdir}/wireplumber.service $w/pipewire-session-manager.service
	install -D -m 0644 ${S}/VERSION ${D}${datadir}/mothership/release
	install -d ${D}${localstatedir}/lib/mothership
}
FILES:${PN} += "${prefix}/local ${systemd_system_unitdir} ${prefix}/lib/systemd ${nonarch_libdir}/tmpfiles.d ${datadir}/mothership /home/mship ${localstatedir}/lib/mothership"

# what the programs start: mship_core::programs (HOST_PACKAGES), by Yocto's names
RDEPENDS:${PN} = "sway-mship swaybg swayidle seatd foot ncurses-terminfo ttf-dejavu-sans ttf-dejavu-sans-mono xkeyboard-config grim wvkbd \
    networkmanager networkmanager-nmcli networkmanager-wifi wpa-supplicant iw wireless-regdb-static rfkill dnsmasq iptables iptables-modules iproute2 iproute2-tc ethtool kmod bluez5 \
    alsa-utils-amixer alsa-utils-aplay alsa-ucm-conf pipewire pipewire-tools pipewire-alsa pipewire-pulse wireplumber wireplumber-scripts wireplumber-modules-meta pipewire-spa-plugins-meta pipewire-modules-meta pipewire-alsa-card-profile \
    libcamera libcamera-gst gstreamer1.0 gstreamer1.0-plugins-base gstreamer1.0-plugins-good-video4linux2 gdk-pixbuf shared-mime-info \
    curl wget ca-certificates xz zstd tar gzip git python3-core python3-io python3-netclient python3-json f2fs-tools e2fsprogs e2fsprogs-e2fsck e2fsprogs-resize2fs \
    openssh-sshd openssh-ssh openssh-keygen openssh-sftp-server tzdata systemd-networkd util-linux util-linux-runuser util-linux-logger coreutils procps gawk grep sed bash shadow \
    crosvm vhost-device-sound hexagonrpcd mship-busybox"
