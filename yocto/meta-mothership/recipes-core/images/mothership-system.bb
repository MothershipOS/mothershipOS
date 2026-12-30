SUMMARY = "The system partition: mothershipOS and everything it runs, read-only, the same on every phone"
LICENSE = "MIT"
inherit image

IMAGE_INSTALL = "base-files base-passwd netbase systemd systemd-serialgetty systemd-networkd systemd-extra-utils systemd-udev-rules udev udev-hwdb \
    dbus polkit os-release less nano iputils-ping mothershipos"
IMAGE_FEATURES = "read-only-rootfs"
# OpenEmbedded drops shadow from read-only images, but mothershipOS starts its chpasswd, useradd and usermod
ROOTFS_RO_UNNEEDED:remove = "shadow"
IMAGE_FSTYPES = "erofs-lz4hc tar.zst"
# one file for every phone, byte for byte (mothership-images compares them): no random UUID
EXTRA_IMAGECMD:append = " -U 6d6f7468-6572-7368-6970-73797374656d"
# nothing is installed that wasn't asked for: what is missing shows in the check (mothership-images), not on the phone
NO_RECOMMENDATIONS = "1"
SYSTEMD_DEFAULT_TARGET = "graphical.target"
# a phone's kernel and modules are in its boot image
PACKAGE_EXCLUDE = "kernel-image-* kernel-module-*"

system_layout() {
	# where mship-init mounts the phone's partition and the boot image's kernel modules
	install -d ${IMAGE_ROOTFS}/persist ${IMAGE_ROOTFS}${nonarch_libdir}/modules ${IMAGE_ROOTFS}${nonarch_libdir}/firmware
	# the same name on every phone; OpenEmbedded puts the machine's in both
	echo mothership > ${IMAGE_ROOTFS}${sysconfdir}/hostname
	sed -i 's/^127\.0\.1\.1.*/127.0.1.1 mothership/' ${IMAGE_ROOTFS}${sysconfdir}/hosts
	# mship-init mounts everything (host-layout.json). OpenEmbedded's fstab has a tmpfs at /var/volatile, where /var/log is:
	# the logs would not outlive a reboot
	echo '# mship-init mounts the partition and its folders: host-layout.json' > ${IMAGE_ROOTFS}${sysconfdir}/fstab
	# /etc is writable (mship-init): OpenEmbedded's settings for a read-only one would make new SSH host keys at every start
	rm -f ${IMAGE_ROOTFS}${sysconfdir}/default/ssh
	# NSS signs its own libraries with a new random key in every build; only its FIPS mode reads that
	find ${IMAGE_ROOTFS}${libdir} -name '*.chk' -delete
	install -d ${IMAGE_ROOTFS}${localstatedir}/volatile/log ${IMAGE_ROOTFS}${localstatedir}/lib/bluetooth
	install -d -m 1777 ${IMAGE_ROOTFS}${localstatedir}/volatile/tmp
	# made on the phone at its first start (kept on data)
	: > ${IMAGE_ROOTFS}${sysconfdir}/machine-id
}
ROOTFS_POSTPROCESS_COMMAND += "system_layout"
