#!/bin/bash
# Build mothershipOS for a phone: yocto/build.sh <machine> [bitbake arguments]
#   yocto/build.sh nio                      the machine's images (mothership-images)
#   yocto/build.sh polaris linux-mothership one recipe
#   yocto/build.sh nio --shell '<command>'  a command in the build environment
# Needs Docker. MSHIP_YOCTO: where layers, downloads, sstate and build output go (default ~/mothership-yocto).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); top=$(cd "$here/.." && pwd); work=${MSHIP_YOCTO:-$HOME/mothership-yocto}
machine=${1:?machine: a device of devices/, e.g. nio}; shift
mkdir -p "$work"/{layers,build/conf,downloads,sstate}
# one build at a time in a work directory: the next one waits for it
exec 9> "$work/lock"; flock -n 9 || { echo "waiting for the build that runs in $work"; flock 9; }

while read -r name url branch rev; do
	case $name in ''|\#*) continue ;; esac
	d=$work/layers/$name
	[ "$(git -C "$d" rev-parse HEAD 2>/dev/null)" = "$rev" ] && continue
	mkdir -p "$d"; git -C "$d" init -q; git -C "$d" remote remove origin 2>/dev/null || true; git -C "$d" remote add origin "$url"
	git -C "$d" fetch -q --depth 1 origin "$rev" || git -C "$d" fetch -q origin "$branch"
	git -C "$d" checkout -q "$rev"
done < "$here/layers.lock"

# the devices' layers (devices/ are submodules: git submodule update --init)
ports=; for l in "$top"/devices/*/yocto/meta-*/conf/layer.conf; do
	[ -f "$l" ] || { echo "no device in devices/: git submodule update --init" >&2; exit 1; }
	l=${l%/conf/layer.conf}; ports+=" /mothershipOS/${l#"$top"/}"; done
cat > "$work/build/conf/bblayers.conf" <<X
# written by yocto/build.sh
POKY_BBLAYERS_CONF_VERSION = "2"
BBPATH = "\${TOPDIR}"
BBFILES ?= ""
BBLAYERS = "/work/layers/openembedded-core/meta /work/layers/meta-openembedded/meta-oe /work/layers/meta-openembedded/meta-python \
 /work/layers/meta-openembedded/meta-networking /work/layers/meta-openembedded/meta-multimedia /work/layers/meta-openembedded/meta-filesystems \
 /work/layers/meta-wayland /mothershipOS/yocto/meta-mothership$ports"
X
cp "$here/local.conf" "$work/build/conf/local.conf"
[ -f "$work/site.conf" ] && cp "$work/site.conf" "$work/build/conf/site.conf"

docker build -q -t mothership-yocto:24.04 "$here/docker" >/dev/null
if [ "${1:-}" = --shell ]; then cmd=$2; else cmd="bitbake $(printf '%q ' "${@:-mothership-images}")"; fi
# BitBake runs its tasks without network in a namespace of their own: Docker's seccomp profile forbids making one
exec docker run --rm --init --name "mship-yocto-$$" -u "$(id -u):$(id -g)" --security-opt seccomp=unconfined \
	-v "$top:/mothershipOS:ro" -v "$work:/work" -e HOME=/work/home -e MACHINE="$machine" -e BB_ENV_PASSTHROUGH_ADDITIONS=MACHINE \
	mothership-yocto:24.04 bash -c "mkdir -p /work/home; cd /work/layers/openembedded-core && . ./oe-init-build-env /work/build /work/layers/bitbake >/dev/null && $cmd"
