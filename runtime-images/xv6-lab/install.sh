#!/bin/sh
# Both base images have a native C compiler, Python 3 and a signed apt source.
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get -o Acquire::Retries=5 update
apt-get -o Acquire::Retries=5 install -y --no-install-recommends \
    binutils-riscv64-unknown-elf gcc-riscv64-unknown-elf make perl qemu-system-misc
rm -rf /var/lib/apt/lists/*
command -v riscv64-unknown-elf-gcc
command -v qemu-system-riscv64
install -d -o 1000 -g 1000 -m 0700 /work/build
install -d -m 0755 /opt/xv6-lab/scripts /opt/xv6-lab/xv6
install -m 0644 /src/scripts/build-xv6.sh /src/scripts/run-xv6.py /opt/xv6-lab/scripts/
install -m 0644 /src/xv6/xv6-source.tar.gz /opt/xv6-lab/xv6/
cd /opt/xv6-lab
printf '%s  %s\n' ece349bbf5d784efd7719a76f9692a075df240eb5d8b6445046838deb51f4791 xv6/xv6-source.tar.gz | sha256sum -c -
tar --no-same-owner --no-same-permissions -xzf xv6/xv6-source.tar.gz
chmod -R a+rX,go-w xv6
install -m 0755 /tools/xv6-run /opt/xv6-lab/
install -m 0755 /tools/xv6-test /usr/local/bin/
