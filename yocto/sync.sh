#!/bin/bash
# Copy mothershipOS with its devices to a build host: yocto/sync.sh <user@host> (then yocto/build.sh there, in
# ~/mothership-yocto/mothershipOS). Only what the build needs; the host's copy is made the same.
set -euo pipefail
host=${1:?user@host}; cd "$(dirname "$0")/.."
rsync -a --delete --exclude .git --exclude /target --exclude /downloads --exclude /docs \
	--exclude '/devices/*/docs' --exclude '/devices/*/kernel-work' --exclude '/devices/*/reports' --exclude '/devices/*/archive' \
	--exclude '/devices/*/unbrick' --exclude '/devices/*/fw-re' --exclude '/devices/*/hardware' --exclude '/devices/*/backups' \
	--exclude '/devices/*/boot/u-boot-src' ./ "$host:mothership-yocto/mothershipOS/"
