#!/bin/bash
# Builds the kernel part and the VM image inside the build distro (WSL NoriOSBuild).
# The firmware part is built on Windows first:
#   cd vm\genesis-efi; $env:CARGO_TARGET_DIR="C:\tt-efi"; cargo build --release --target x86_64-unknown-uefi
set -e
SRC="$(cd "$(dirname "$0")" && pwd)"
B=/root/trinity-vm
EFI=/mnt/c/tt-efi/x86_64-unknown-uefi/release/trinity-genesis-efi.efi

rm -rf $B/build $B/esp $B/initrd
mkdir -p $B/build $B/esp/EFI/BOOT $B/initrd/bin $B/initrd/proc $B/initrd/sys $B/initrd/dev
cp -r "$SRC/foundation-kmod" "$SRC/intelligence" $B/build/

make -s -C $B/build/foundation-kmod KDIR=/usr/src/linux-headers-6.8.0-149-generic
gcc -O2 -static -Wall -o $B/build/trinity-intelligence $B/build/intelligence/trinity-intelligence.c

cp /bin/busybox $B/initrd/bin/busybox
cp "$SRC/init" $B/initrd/init
sed -i 's/\r$//' $B/initrd/init
chmod +x $B/initrd/init
cp $B/build/foundation-kmod/trinity_foundation.ko $B/build/trinity-intelligence $B/initrd/
(cd $B/initrd && find . | cpio -o -H newc --quiet | gzip -9 > $B/esp/initrd.img)

cp "$EFI" $B/esp/EFI/BOOT/BOOTX64.EFI
cp $B/kernel/root/boot/vmlinuz-6.8.0-149-generic $B/esp/vmlinuz.efi
ls -la $B/esp $B/esp/EFI/BOOT
modinfo $B/build/foundation-kmod/trinity_foundation.ko | grep -E "vermagic|description|import_ns"
