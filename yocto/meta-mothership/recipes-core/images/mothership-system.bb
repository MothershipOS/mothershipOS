SUMMARY = "The system partition: mothershipOS and everything it runs, read-only, the same on every phone"
LICENSE = "MIT"
inherit image

IMAGE_INSTALL = "base-files base-passwd netbase systemd systemd-serialgetty systemd-networkd systemd-extra-utils systemd-udev-rules udev udev-hwdb \
    dbus polkit os-release less nano iputils-ping mothershipos"
IMAGE_FEATURES = "read-only-rootfs"
# OpenEmbedded drops shadow from read-only images, but mothershipOS starts its chpasswd, useradd and usermod
ROOTFS_RO_UNNEEDED:remove = "shadow"
IMAGE_FSTYPES = "erofs-lz4hc tar.zst"
# nothing is installed that wasn't asked for: what is missing shows in the check (mothership-images), not on the phone
NO_RECOMMENDATIONS = "1"
SYSTEMD_DEFAULT_TARGET = "graphical.target"
# a phone's kernel and modules are in its boot image
PACKAGE_EXCLUDE = "kernel-image-* kernel-module-*"

system_layout() {
	# where data and the boot image's kernel modules are mounted
	install -d ${IMAGE_ROOTFS}/data ${IMAGE_ROOTFS}/persist ${IMAGE_ROOTFS}${nonarch_libdir}/modules ${IMAGE_ROOTFS}${nonarch_libdir}/firmware
	echo mothership > ${IMAGE_ROOTFS}${sysconfdir}/hostname
	# mship-init mounts / (read-only) and its writable folders; the data partitions are the port's (its etc/fstab).
	# OpenEmbedded's has a tmpfs at /var/volatile, where /var/log is: the logs would not outlive a reboot
	echo '# the data partitions: the port has its own' > ${IMAGE_ROOTFS}${sysconfdir}/fstab
	install -d ${IMAGE_ROOTFS}${localstatedir}/volatile/log ${IMAGE_ROOTFS}${localstatedir}/lib/bluetooth
	install -d -m 1777 ${IMAGE_ROOTFS}${localstatedir}/volatile/tmp
	# made on the phone at its first start (kept on data)
	: > ${IMAGE_ROOTFS}${sysconfdir}/machine-id
}
ROOTFS_POSTPROCESS_COMMAND += "system_layout"
