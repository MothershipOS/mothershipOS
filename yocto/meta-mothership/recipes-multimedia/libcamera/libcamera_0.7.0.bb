# The version the cameras were brought up with (nio, devices/nio/docs/camera.md); meta-multimedia has 0.6.0, whose software
# ISP has no GPU debayer and no Adjust algorithm, which the ports' tuning files name. Everything else is that recipe's.
require recipes-multimedia/libcamera/libcamera_0.6.0.bb

# its patch is for clang with libc++ only
SRC_URI = "git://git.libcamera.org/libcamera/libcamera.git;protocol=https;branch=master;tag=v${PV}"
SRCREV = "b7854fd07d42168f099b5ce30d1702e0e0875bf5"

# CAMSS (simple, with the software ISP) and USB cameras
LIBCAMERA_PIPELINES:aarch64 = "simple,uvcvideo"
EXTRA_OEMESON += "-Dipas=simple"

# the GPU debayer; without these meson leaves it out and says nothing
DEPENDS += "virtual/egl virtual/libgles2"
do_configure:append() {
    grep -q "define HAVE_DEBAYER_EGL 1" ${B}/config.h || bbfatal "libcamera would be built without its GPU debayer (HAVE_DEBAYER_EGL)"
}
