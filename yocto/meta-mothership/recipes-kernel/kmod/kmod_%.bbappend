# The kernel's modules are .ko.zst. Without zstd, depmod (at build time) writes an empty modules.dep without an error, and
# modprobe on the phone can't load them.
PACKAGECONFIG:append = " zstd"
