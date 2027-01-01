# The image `cargo xtask` runs in: checks the workspace, and cross-compiles it for the phone (aarch64) to try a program out
# (mship-dev try). The arm64 -dev packages give the shell, the presenter and the home screen their libraries (GTK 4,
# libadwaita, libdrm, GBM, EGL), the others let the home screen's tests link; what goes on a phone is built with ./build.
FROM ubuntu:26.04
ENV DEBIAN_FRONTEND=noninteractive
RUN dpkg --add-architecture arm64 \
 && sed -i 's/^Types: deb$/Types: deb\nArchitectures: amd64 arm64/' /etc/apt/sources.list.d/ubuntu.sources \
 && apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends \
	ca-certificates curl git pkg-config build-essential clang \
	gcc-aarch64-linux-gnu g++-aarch64-linux-gnu libc6-dev-arm64-cross \
	libgtk-4-dev:arm64 libadwaita-1-dev:arm64 libdrm-dev:arm64 libwayland-dev:arm64 libudev-dev:arm64 libgbm-dev:arm64 \
	libegl-dev:arm64 libgles-dev:arm64 libxkbcommon-dev:arm64 libfontconfig-dev:arm64 \
	libegl-dev libgles-dev libwayland-dev libxkbcommon-dev libfontconfig-dev xkb-data \
	libdbus-1-dev:arm64 libgdk-pixbuf-2.0-dev:arm64 e2fsprogs python3 device-tree-compiler busybox \
 && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain stable \
	--target aarch64-unknown-linux-gnu --component clippy,rustfmt \
 && chmod -R a+rwX /opt/cargo /opt/rustup
# cross pkg-config: the arm64 .pc files; linker: the aarch64 gcc
ENV PKG_CONFIG_ALLOW_CROSS=1 \
    PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
    CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-g++ \
    BINDGEN_EXTRA_CLANG_ARGS_aarch64_unknown_linux_gnu="--sysroot=/ -I/usr/include/aarch64-linux-gnu"
WORKDIR /src
