# What every phone shares. One CPU tune for all of them, so the system is built once and is the same on each phone:
# Armv8.2 with crypto, which the SDM845's and the SM8250's cores have.
DEFAULTTUNE ?= "armv8-2a-crypto"
require conf/machine/include/arm/arch-armv8-2a.inc
MACHINE_FEATURES = "alsa bluetooth touchscreen usbgadget usbhost wifi rtc"
KERNEL_IMAGETYPE = "Image"
# the modules ship in the boot image (mship-init mounts them), never in the system
MACHINE_ESSENTIAL_EXTRA_RRECOMMENDS = ""
RRECOMMENDS:${KERNEL_PACKAGE_NAME}-base = ""
SERIAL_CONSOLES = ""
