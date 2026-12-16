#!/bin/bash
# Boots the VM once: UEFI firmware -> Genesis -> Linux with Foundation -> Intelligence -> power off.
#   run.sh <log file> [fresh]     "fresh" starts from an empty firmware store (first boot ever)
set -e
B=/root/trinity-vm
LOG="$1"
if [ "$2" = fresh ] || [ ! -f $B/vars.fd ]; then
    cp /usr/share/OVMF/OVMF_VARS_4M.fd $B/vars.fd
fi
modprobe kvm_amd 2>/dev/null || true
ACCEL=tcg; CPU=max
if [ -w /dev/kvm ]; then ACCEL=kvm; CPU=host; fi
echo "== QEMU, acceleration: $ACCEL ==" > "$LOG"
timeout 240 qemu-system-x86_64 -machine q35 -accel $ACCEL -cpu $CPU -smp 2 -m 1024 \
    -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
    -drive if=pflash,format=raw,file=$B/vars.fd \
    -drive if=none,id=esp,format=raw,readonly=on,file=fat:$B/esp -device virtio-blk-pci,drive=esp \
    -net none -display none -serial stdio -no-reboot < /dev/null >> "$LOG" 2>&1 || echo "== QEMU ended with $? ==" >> "$LOG"
# The firmware draws its screen with escape codes; keep the text.
sed -i -e 's/\x1b\[[0-9;?=]*[A-Za-z]//g' -e 's/\r//g' "$LOG"
grep -c TRINITY-VM-DONE "$LOG" || true
