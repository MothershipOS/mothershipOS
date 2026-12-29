# The Yocto build host: what BitBake needs from the machine; everything else it builds or downloads, pinned.
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive LANG=en_US.UTF-8
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends \
	build-essential ccache chrpath cpio debianutils diffstat file gawk git iputils-ping libacl1 locales lz4 \
	python3 python3-git python3-jinja2 python3-pexpect python3-pip python3-subunit python3-websockets \
	socat texinfo unzip wget xz-utils zstd ca-certificates \
 && locale-gen en_US.UTF-8 && rm -rf /var/lib/apt/lists/*
COPY ccache.conf /etc/ccache.conf
