# The Cargo workspace of this repository, built from the working tree.
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"
PV = "2026.1"

CRATES_LOCK = "${MOTHERSHIP_DIR}/Cargo.lock"
inherit cargo cargo-lock-crates pkgconfig

FILESEXTRAPATHS:prepend := "${MOTHERSHIP_DIR}:"
SRC_URI = "file://Cargo.toml;subdir=src file://Cargo.lock;subdir=src file://VERSION;subdir=src file://host-layout.json;subdir=src file://handles.json;subdir=src \
           file://crates;subdir=src file://xtask;subdir=src file://dist;subdir=src"
S = "${UNPACKDIR}/src"
