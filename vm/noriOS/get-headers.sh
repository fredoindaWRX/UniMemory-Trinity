#!/bin/bash
# Owner-approved 2026-12-03: the two header packages for the Nori OS image's kernel (6.8.0-147), unpacked only.
set -e
D=/root/trinity-vm/headers-147
mkdir -p $D && cd $D
apt-get download linux-headers-6.8.0-147-generic=6.8.0-147.147 linux-headers-6.8.0-147=6.8.0-147.147
echo "8acc8adee7f81b66adc95dfad5989c03a154bcc20dd91e52efd7f1e63db82109  linux-headers-6.8.0-147-generic_6.8.0-147.147_amd64.deb
16c59831600aa76bbf2ce56000a7874a5c7b52f9507ae3deb0e633f1d71078bf  linux-headers-6.8.0-147_6.8.0-147.147_all.deb" | sha256sum -c
for deb in *.deb; do dpkg -x $deb root; done
ls root/usr/src
