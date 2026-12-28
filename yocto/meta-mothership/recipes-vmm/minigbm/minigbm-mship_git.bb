SUMMARY = "minigbm with its msm backend, a static library for crosvm (the VMs' buffers are real msm GEM buffers)"
LICENSE = "BSD-3-Clause"
LIC_FILES_CHKSUM = "file://LICENSE;md5=72f855f00b364ec8bdc025e1a36b39c3"
GPU_PROJECT = "minigbm"
inherit mothership-gpu-source pkgconfig
DEPENDS = "libdrm"
# NV12 stays linear: the VMs' video decoder writes linear NV12 into these buffers
CFLAGS += "-DDRV_MSM -DQCOM_DISABLE_COMPRESSED_NV12"
do_compile() {
	export CC="${CC}" AR="${AR}" CFLAGS="${CFLAGS}"
	oe_runmake DRV_MSM=1 OUT=${S}/out "CC_STATIC_LIBRARY(libminigbm.pie.a)"
}
do_install() {
	install -D -m 0644 ${S}/out/libminigbm.pie.a ${D}${GPU_PREFIX}/minigbm/libgbm.a
	install -d ${D}${GPU_PREFIX}/minigbm/pkgconfig
	printf 'Name: gbm\nDescription: minigbm (msm), static\nVersion: 99.0.0\nLibs: -L%s -lgbm -ldrm\nCflags:\n' ${GPU_PREFIX}/minigbm > ${D}${GPU_PREFIX}/minigbm/pkgconfig/gbm.pc
}
FILES:${PN}-staticdev = "${GPU_PREFIX}"
ALLOW_EMPTY:${PN} = "1"
