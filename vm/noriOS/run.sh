#!/bin/bash
# Boots the Trinity copy of Nori OS once, the way the USB image was tested (q35, UEFI, 3 GB, 4 processors).
#   run.sh <log> [fresh]    "fresh" = empty firmware store, as a PC meeting the stick for the first time
# The disk is opened with snapshot=on, so the copy is never changed by a boot; only the firmware store is.
set -e
B=/root/trinity-vm/noriOS
LOG="$1"
if [ "$2" = fresh ] || [ ! -f $B/vars.fd ]; then cp /usr/share/OVMF/OVMF_VARS_4M.fd $B/vars.fd; fi
modprobe kvm_amd 2>/dev/null || true
ACCEL=tcg; CPU=max
if [ -w /dev/kvm ]; then ACCEL=kvm; CPU=host; fi
echo "== QEMU, acceleration: $ACCEL ==" > "$LOG"
timeout 600 qemu-system-x86_64 -machine q35 -accel $ACCEL -cpu $CPU -smp 4 -m 3072 \
    -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
    -drive if=pflash,format=raw,file=$B/vars.fd \
    -drive if=virtio,format=raw,snapshot=on,file=$B/nori-os-trinity.img \
    -vga std -nic none -display none -monitor none -serial "file:$LOG.serial" -no-reboot < /dev/null >> "$LOG" 2>&1 || echo "== QEMU ended with $? ==" >> "$LOG"
sed -e 's/\x1b\[[0-9;?=]*[A-Za-z]//g' -e 's/\r//g' "$LOG.serial" >> "$LOG"
rm -f "$LOG.serial"
grep -a -E "TRINITY-NORIOS-DONE|NORI_USB_BOOT_WINDOW_OK" "$LOG" | sort | uniq -c
