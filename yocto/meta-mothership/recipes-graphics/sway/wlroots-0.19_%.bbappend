# mothershipOS's change: a leased CRTC stays with its lessee, so the panel and the USB-C display can be lent to two VMs at once
SRC_URI += "file://${MOTHERSHIP_DIR}/host/sway/wlroots-patches/0001-drm-keep-leased-crtcs.patch"
PACKAGECONFIG:remove = "xwayland x11"
