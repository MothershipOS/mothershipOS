#!/bin/sh
# On the phone, as root (mship-dev handles sends it): on-phone.sh install <address of handle-test.tar> | remove
# Everything is in one folder of the phone's data; the unit that puts a cut-off run back is part of the images.
D=/var/lib/mothership/handle-test
bad() { echo "FAILED: $*"; exit 1; }
# what the package has, by its own list; then the folders, which have to be empty
clear() {
	[ -f "$1/SHA256SUMS" ] && (cd "$1" && cut -c67- SHA256SUMS | while read -r f; do rm -f "./$f"; done)
	rm -f "$1/SHA256SUMS"
	[ ! -d "$1" ] || busybox find "$1" -depth -type d -exec rmdir {} + || bad "$1 has other files in it"
}
case $1 in
install)
	[ -f /var/lib/mothership/handle-tests.restore.json ] && bad "a run was cut off and not put back: $D/mship-handle-test --restore first"
	clear "$D"; mkdir -p "$D" && busybox wget -q -O - "$2" | tar -xf - -C "$D" || bad "copying"
	(cd "$D" && sha256sum -c SHA256SUMS > /dev/null) || bad checksums
	sync; echo INSTALLED ;;
remove)
	systemctl is-active --quiet handle-test-run && bad "a run is going on: systemctl stop handle-test-run (it puts everything back)"
	if [ -x "$D/mship-handle-test" ]; then "$D/mship-handle-test" --restore || bad "not everything is as it was: nothing removed"; fi
	[ -d /var/lib/mothership/vms/handle-test ] && bad "the test VM's directory is still there"
	clear "$D"; sync; echo REMOVED ;;
esac
