#!/bin/sh
# On the phone, as root (mship-dev handles sends it): on-phone.sh install <unpacked folder> | remove
B=/usr/local/bin/mship-handle-test; D=/usr/local/share/mothership/handle-test; U=/etc/systemd/system/mship-handle-test-restore.service
bad() { echo "FAILED: $*"; exit 1; }
case $1 in
install)
	[ -f /var/lib/mothership/handle-tests.restore.json ] && bad "a run was cut off and not put back: mship-handle-test --restore first"
	(cd "$2" && sha256sum -c SHA256SUMS >/dev/null) || bad checksums
	mkdir -p /usr/local/bin /usr/local/share/mothership && rm -rf "$D" && cp -r "$2/handle-test" "$D" || bad "copying"
	cp "$2/mship-handle-test" "$B.new" && chmod 755 "$B.new" && mv "$B.new" "$B" || bad "copying"
	# the phone restarted in the middle of a run: the user's assignments come back at boot
	cat > "$U" <<'S'
[Unit]
Description=mothershipOS handle tests: put back what a run that was cut off left changed
ConditionPathExists=/var/lib/mothership/handle-tests.restore.json
After=mothershipd.service
[Service]
Type=oneshot
ExecStart=/usr/local/bin/mship-handle-test --restore
[Install]
WantedBy=multi-user.target
S
	systemctl daemon-reload && systemctl enable mship-handle-test-restore.service 2>/dev/null || bad "the restore unit"
	sync; echo INSTALLED ;;
remove)
	systemctl is-active --quiet handle-test-run && bad "a run is going on: systemctl stop handle-test-run (it puts everything back)"
	if [ -x "$B" ]; then "$B" --restore || bad "not everything is as it was: nothing removed"; fi
	[ -d /var/lib/mothership/vms/handle-test ] && bad "the test VM's directory is still there"
	systemctl disable mship-handle-test-restore.service 2>/dev/null
	rm -rf "$D" "$B" "$U"; systemctl daemon-reload; sync; echo REMOVED ;;
esac
