#!/bin/bash
# Read-only look inside the Nori OS USB image: partitions, kernel, boot files.
set -e
IMG=/mnt/c/Nori/nori-os/.build/usb-image-20261117/nori-os-usb-v0.img
ls -la $IMG
sfdisk -l $IMG || true
LOOP=$(losetup -r -f --show -P $IMG)
trap 'umount /mnt/tnos-r 2>/dev/null; umount /mnt/tnos-e 2>/dev/null; losetup -d $LOOP' EXIT
lsblk -o NAME,SIZE,FSTYPE,LABEL $LOOP
mkdir -p /mnt/tnos-r /mnt/tnos-e
for p in ${LOOP}p*; do t=$(blkid -o value -s TYPE $p || true); echo "$p $t"; done
ROOTP=$(for p in ${LOOP}p*; do [ "$(blkid -o value -s TYPE $p)" = ext4 ] && echo $p; done | head -1)
ESP=$(for p in ${LOOP}p*; do [ "$(blkid -o value -s TYPE $p)" = vfat ] && echo $p; done | head -1)
mount -o ro,noload $ROOTP /mnt/tnos-r
mount -o ro $ESP /mnt/tnos-e
ls /mnt/tnos-r/boot /mnt/tnos-r/lib/modules
find /mnt/tnos-e -maxdepth 3 | head -30
grep -E "^Package: linux-(image|headers|modules)" /mnt/tnos-r/var/lib/dpkg/status || true
grep -i efivar /mnt/tnos-r/boot/config-* | head
cat /mnt/tnos-r/etc/fstab
df -h /root
