SUMMARY = "virglrenderer with the msm DRM native context only: the VMs' GPU (crosvm's own copy)"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://COPYING;md5=c81c08eeefd9418fca8f88309a76db10"
GPU_PROJECT = "virglrenderer"
inherit mothership-gpu-source meson pkgconfig python3native
DEPENDS = "libdrm virtual/libgbm virtual/egl libepoxy python3-pyyaml-native"
# only its own folders: the recipe's prefix also says where the libraries it needs are found
EXTRA_OEMESON = "--prefix=${GPU_PREFIX} --libdir=${GPU_PREFIX}/lib --includedir=${GPU_PREFIX}/include --bindir=${GPU_PREFIX}/bin \
    --datadir=${GPU_PREFIX}/share -Ddrm-renderers=msm -Dvenus=false --buildtype=release"
# crosvm's private library, nobody else's
PRIVATE_LIBS = "libvirglrenderer.so.1"
FILES:${PN} = "${GPU_PREFIX}/lib/*.so.*"
FILES:${PN}-dev = "${GPU_PREFIX}/include ${GPU_PREFIX}/lib/*.so ${GPU_PREFIX}/lib/pkgconfig ${GPU_PREFIX}/bin"
INSANE_SKIP:${PN} += "libdir"
