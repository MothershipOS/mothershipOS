#!/bin/bash
# The test VM's kernel: the Linux guests' (the Ubuntu VM's repository: linux/ with its source, patches and defconfig, and
# mothershipOS's guest/drivers built in) with the patches here. The VMs' own kernel is not touched.
#   build.sh UBUNTU_VM_REPOSITORY OUT_DIR     makes OUT_DIR/Image; needs curl, python3, an aarch64-linux-gnu- gcc and the kernel's build tools
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); repo=$(cd "$here/../../../.." && pwd); linux=$(cd "$1/linux" && pwd); mkdir -p "$2"; out=$(cd "$2" && pwd)
read -r version url sum < <(python3 -c 'import json, sys; s = json.load(open(sys.argv[1])); print(s["version"], s["url"], s["sha256"])' "$linux/source.json")
tar=$out/${url##*/}; tree=$out/linux-$version
echo "$sum  $tar" | sha256sum -c --quiet 2>/dev/null || { curl -fL -o "$tar" "$url"; echo "$sum  $tar" | sha256sum -c --quiet; }
rm -rf "$tree"; tar -xf "$tar" -C "$out"
for p in "$linux"/patches/*.patch "$here"/*.patch; do patch -d "$tree" -p1 --fuzz=0 < "$p"; done
mkdir "$tree/drivers/mothership"
for f in Kconfig Makefile virtio_media mship_wifi; do cp -r "$repo/guest/drivers/$f" "$tree/drivers/mothership/"; done
sed -i '$i source "drivers/mothership/Kconfig"' "$tree/drivers/Kconfig"
echo 'obj-y += mothership/' >> "$tree/drivers/Makefile"
cp "$linux/defconfig" "$tree/arch/arm64/configs/mothership_guest_defconfig"
echo CONFIG_RTC_DRV_PL031=y >> "$tree/arch/arm64/configs/mothership_guest_defconfig" # mship.alarm
make=(make -s -C "$tree" "O=$out/build" ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- "-j${SLOT_JOBS:-$(nproc)}")
"${make[@]}" mothership_guest_defconfig
"${make[@]}" Image
cp "$out/build/arch/arm64/boot/Image" "$out/Image"
echo "$out/Image"
