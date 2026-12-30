#!/bin/sh
# On the phone, as root; `mship-dev install` and `deploy` send it. It runs in the images, in the RAM host (busybox) and in a
# root from before the images.
#   install.sh images <url> <boot partition> <boot sha256> <system sha256> <port sha256>
#   install.sh boot   <url> <boot partition> <boot sha256>
#   install.sh back   <boot partition>
# REBOOT=1: restart when done. DATA, BOOT: a test's folder and file.
# On the data partition, in mship-images: next/ (being written), current/ (starts), previous/ (before it), boot.old (what the
# boot partition had). mship-init takes previous/ when current/ is missing, so the power may go at any line; only while the
# boot partition itself is written it must not.
set -u
stop() { echo "FAILED: $*"; exit 1; }
sum() { sha256sum "$1" | cut -d' ' -f1; }
start_of() { head -c "$2" "$1" | sha256sum | cut -d' ' -f1; }
# <name on the PC> <file> <sha256>
get() { busybox wget -q -O "$2" "$url/$1" && [ "$(sum "$2")" = "$3" ] || stop "$1 didn't arrive whole"; }
# a set is a folder with these two files and nothing else
whole() { [ -f "$1/system.erofs" ] && [ -f "$1/port.erofs" ]; }
drop() { if [ -d "$I/$1" ]; then rm -f "$I/$1/system.erofs" "$I/$1/port.erofs"; rmdir "$I/$1" || stop "$I/$1 has other files in it"; fi; }

# where the whole partition (not a folder of it) is mounted
data() {
	[ -z "${DATA:-}" ] || { echo "$DATA"; return; }
	for d in /persist /var/lib/mothership /newdata; do
		grep -q "^[^ ]* [^ ]* [^ ]* / $d " /proc/self/mountinfo && { echo $d; return; }
	done
	[ "$(readlink /proc/1/exe)" = /init ] && /init data
}

boot_part() {
	P=${BOOT:-}
	if [ -n "$P" ]; then size=$(stat -c %s "$P"); return; fi
	for d in /sys/class/block/*; do
		if grep -qx "PARTNAME=$1" "$d/uevent"; then P=/dev/$(basename "$d"); size=$(($(cat "$d/size") * 512)); fi
	done
	[ -n "$P" ] || stop "no partition $1"
}

# <file>: onto the boot partition, and read back
put() {
	dd if="$1" of="$P" bs=1M conv=fsync,notrunc 2>/dev/null
	sync; [ -n "${BOOT:-}" ] || echo 3 > /proc/sys/vm/drop_caches
	[ "$(start_of "$P" "$(stat -c %s "$1")")" = "$(sum "$1")" ]
}

# <file>: onto the boot partition; what was there is kept as boot.old, and comes back when the new one can't be read back
write_boot() {
	n=$(stat -c %s "$1")
	[ "$n" -le "$size" ] || stop "the boot image is larger than its partition"
	if [ "$(start_of "$P" "$n")" = "$(sum "$1")" ]; then echo "boot image: already there"; return; fi
	dd if="$P" of="$I/boot.keep" bs=1M 2>/dev/null && sync || stop "the present boot image can't be kept"
	if ! put "$1"; then
		put "$I/boot.keep" && stop "the boot image can't be read back; the one before is there again"
		stop "the boot partition can't be written: do NOT restart the phone"
	fi
	mv "$I/boot.keep" "$I/boot.old"
	echo "boot image: written to $P and read back"
}

done_with() {
	sync; echo "$1"
	[ -n "${REBOOT:-}" ] || exit 0
	echo "restarting"
	if [ -d /run/systemd/system ]; then (sleep 1; systemctl reboot) > /dev/null 2>&1 &
	else (sleep 1; reboot -f) > /dev/null 2>&1 & fi
	exit 0
}

mode=$1; shift
D=$(data); [ -d "$D" ] || stop "no data partition: an ext4 partition labelled mship-data (the port's docs/boot.md)"
I=$D/mship-images; mkdir -p "$I"; rm -f "$I/boot.keep" "$I/boot.new"
if [ -n "${REBOOT:-}" ]; then
	for p in /proc/[0-9]*/exe; do case $(readlink "$p") in */crosvm) stop "VMs are running: stop them first" ;; esac; done
fi
case $mode in
images)
	url=$1; boot_part "$2"
	[ -d "$D/vms" ] && [ ! -e "$D/mothership" ] && stop "the VMs aren't in the partition's folder mothership: the port's docs/boot.md says how they get there"
	drop next; drop failed; mkdir "$I/next"
	get system.erofs "$I/next/system.erofs" "$4"; get port.erofs "$I/next/port.erofs" "$5"; get boot "$I/boot.new" "$3"
	sync
	# images that lie directly in mship-images (from before there were sets) are the ones before these
	if [ ! -d "$I/current" ] && whole "$I"; then
		mkdir -p "$I/adopt"; ln -f "$I/system.erofs" "$I/port.erofs" "$I/adopt/" && mv "$I/adopt" "$I/current"
	fi
	if whole "$I/current"; then drop previous; mv "$I/current" "$I/previous"; else drop current; fi
	mv "$I/next" "$I/current" || stop "the images can't be put in place"
	sync; echo "images: in mship-images/current"
	write_boot "$I/boot.new"; rm -f "$I/boot.new"
	# only now: until here the boot image from before could start them
	rm -f "$I/system.erofs" "$I/port.erofs"
	done_with INSTALLED ;;
boot)
	url=$1; boot_part "$2"
	whole "$I/current" || whole "$I" || stop "the phone has no images it could start: mship-dev install"
	get boot "$I/boot.new" "$3"
	write_boot "$I/boot.new"; rm -f "$I/boot.new"
	done_with INSTALLED ;;
back)
	boot_part "$1"
	[ -f "$I/boot.old" ] || stop "there is no boot image from before"
	if whole "$I/previous"; then
		drop next; mv "$I/current" "$I/next"; mv "$I/previous" "$I/current"; mv "$I/next" "$I/previous"
		# a boot image from before there were sets looks for them here
		ln -f "$I/current/system.erofs" "$I/current/port.erofs" "$I/"
		echo "images: the ones from before"
	elif [ -d "$D/mothership" ] && [ ! -L "$D/mothership" ]; then
		stop "there are no images from before"
	fi
	write_boot "$I/boot.old"
	done_with BACK ;;
*) stop "images, boot or back" ;;
esac
