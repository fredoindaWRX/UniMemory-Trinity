#!/bin/bash
# Unpacks the VM's kernel (Ubuntu 6.8.0-149-generic) beside the build, without installing it into the build distro.
set -e
cd /root/trinity-vm/kernel
for deb in *.deb; do
    dpkg -x "$deb" root
done
ls -la root/boot
grep -E "CONFIG_EFIVAR_FS=|CONFIG_EFI_STUB=|CONFIG_SERIAL_8250_CONSOLE=|CONFIG_MODULE_SIG_FORCE|CONFIG_SECURITY_LOCKDOWN_LSM=|CONFIG_PSI=|CONFIG_BLK_DEV_INITRD=|CONFIG_EFI=|CONFIG_DEVTMPFS=" root/boot/config-*
