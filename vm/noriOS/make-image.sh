#!/bin/bash
# Makes a COPY of the Nori OS USB image with UniMemory Trinity built in. The original under
# C:\Nori\nori-os is only read. Run inside WSL NoriOSBuild as root.
#   Genesis      becomes the image's first UEFI program (\EFI\BOOT\BOOTX64.EFI) and then starts the
#                image's own boot chain (shim -> GRUB -> Linux 6.8.0-147), unchanged.
#   Foundation   the kernel module, built for 6.8.0-147, loaded at every boot in shadow mode.
#   Intelligence the trial program; it runs at boot only while /etc/trinity/run-test exists (this test copy).
set -e
SRC="$(cd "$(dirname "$0")/.." && pwd)"
ORIG=/mnt/c/Nori/nori-os/.build/usb-image-20261117/nori-os-usb-v0.img
ORIG_SHA=$(cut -d ' ' -f 1 /mnt/c/Nori/nori-os/.build/usb-image-20261117/nori-os-usb-v0.img.sha256)
EFI=/mnt/c/tt-efi/x86_64-unknown-uefi/release/trinity-genesis-efi.efi
KDIR=/root/trinity-vm/headers-147/root/usr/src/linux-headers-6.8.0-147-generic
KVER=6.8.0-147-generic
B=/root/trinity-vm/noriOS
IMG=$B/nori-os-trinity.img

mkdir -p $B
rm -rf $B/build && mkdir -p $B/build
cp -r "$SRC/foundation-kmod" "$SRC/intelligence" $B/build/
make -s -C $B/build/foundation-kmod KDIR=$KDIR
modinfo $B/build/foundation-kmod/trinity_foundation.ko | grep -E "vermagic|import_ns"
gcc -O2 -static -Wall -o $B/build/trinity-intelligence $B/build/intelligence/trinity-intelligence.c
gcc -O2 -static -Wall -o $B/build/trinity-nori $B/build/intelligence/trinity-nori.c

echo "== checking the original image =="
[ "$(sha256sum $ORIG | cut -d ' ' -f 1)" = "$ORIG_SHA" ] || { echo "original image does not match its .sha256"; exit 1; }
cp --sparse=always $ORIG $IMG

LOOP=$(losetup -f --show -P $IMG)
cleanup() { umount $B/mnt-esp 2>/dev/null || true; umount $B/mnt-root 2>/dev/null || true; losetup -d $LOOP; }
trap cleanup EXIT
mkdir -p $B/mnt-esp $B/mnt-root
mount ${LOOP}p15 $B/mnt-esp
mount ${LOOP}p1 $B/mnt-root

# Firmware: Genesis first; the original removable loader is kept beside it for rollback.
E=$B/mnt-esp/EFI/BOOT
[ -f $E/BOOTX64.EFI.nori-original ] || mv $E/BOOTX64.EFI $E/BOOTX64.EFI.nori-original
cp $EFI $E/BOOTX64.EFI
[ -f $B/mnt-esp/EFI/ubuntu/shimx64.efi ]

# Kernel: the module, loaded at every boot.
R=$B/mnt-root
install -D -m 0644 $B/build/foundation-kmod/trinity_foundation.ko $R/lib/modules/$KVER/updates/trinity/trinity_foundation.ko
depmod -b $R $KVER
echo trinity_foundation > $R/etc/modules-load.d/trinity.conf

# Programs: Intelligence knows which processes are Nori's and tells Foundation, at every boot.
install -m 0755 $B/build/trinity-nori $R/usr/local/bin/trinity-nori
install -d $R/etc/trinity
sed 's/\r$//' "$SRC/noriOS/nori.conf" > $R/etc/trinity/nori.conf
sed 's/\r$//' "$SRC/noriOS/trinity-nori.service" > $R/etc/systemd/system/trinity-nori.service
ln -sf /etc/systemd/system/trinity-nori.service $R/etc/systemd/system/multi-user.target.wants/trinity-nori.service

# The trial, for this test copy only.
install -m 0755 $B/build/trinity-intelligence $R/usr/local/bin/trinity-intelligence
sed 's/\r$//' "$SRC/noriOS/trinity-nori-test.sh" > $R/usr/local/sbin/trinity-nori-test.sh
echo poweroff > $R/etc/trinity/run-test
sed 's/\r$//' "$SRC/noriOS/trinity-test.service" > $R/etc/systemd/system/trinity-test.service
ln -sf /etc/systemd/system/trinity-test.service $R/etc/systemd/system/multi-user.target.wants/trinity-test.service

sync
ls -la $E
echo "== made $IMG =="
