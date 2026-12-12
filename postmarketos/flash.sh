#!/bin/sh
# Install postmarketOS on a Volla Phone Plinius over fastboot.
#
# The bootloader must be unlocked (fastboot flashing unlock, which wipes the
# phone). Start the phone in fastboot mode, connect it over USB and run:
#
#   flash.sh [DIR]     DIR: the release files (default: next to this script)
#
# From the stock bootloader this writes U-Boot to boot_a and reboots into
# U-Boot's fastboot; from U-Boot's fastboot it updates U-Boot in place.
# Then it writes the postmarketOS boot image to boot_b and the disk image to
# userdata, which ERASES the user data on the phone, and reboots.
set -eu

D=${1:-$(dirname "$0")}
cd "$D"

die() { echo "error: $*" >&2; exit 1; }
for t in fastboot zstd sha256sum; do
	command -v $t >/dev/null || die "$t not found (install android-tools / zstd)"
done
sha256sum -c --quiet SHA256SUMS || die "checksum mismatch, download again"

wait_fastboot() {
	i=0
	until fastboot devices 2>/dev/null | grep -q .; do
		i=$((i + 1))
		[ $i -gt "$1" ] && return 1
		sleep 1
	done
}
is_uboot() {
	fastboot getvar version-bootloader 2>&1 | grep -q "U-Boot"
}

echo ">> Waiting for the phone in fastboot mode"
wait_fastboot 600 || die "no fastboot device"

if is_uboot; then
	echo ">> U-Boot: updating U-Boot in boot_a"
	fastboot flash boot_a boot-uboot.img
else
	echo ">> Stock bootloader: writing U-Boot to boot_a"
	fastboot flash boot_a boot-uboot.img
	fastboot reboot
	echo ">> Waiting for U-Boot's fastboot. With nothing to boot, U-Boot"
	echo "   starts it on its own; otherwise hold Volume Up while it starts"
	echo "   and choose 'Enable fastboot mode'."
	sleep 5
	wait_fastboot 300 || die "no fastboot device after the reboot"
	is_uboot || die "the phone did not come back in U-Boot's fastboot"
fi

printf ">> This erases all user data on the phone. Continue? [y/N] "
read -r a
[ "$a" = y ] || [ "$a" = Y ] || die "aborted"

T=$(mktemp -d "${TMPDIR:-/tmp}/plinius-flash.XXXXXX")
trap 'rm -rf "$T"' EXIT
echo ">> Unpacking the disk image"
zstd -q -d pmos.simg.zst -o "$T/pmos.simg"

echo ">> Writing the boot image to boot_b"
fastboot flash boot_b boot.img
echo ">> Writing the disk image to userdata"
fastboot flash userdata "$T/pmos.simg"
fastboot reboot
echo ">> Done. The first boot takes longer: it grows the root file system"
echo "   and imports the phone's modem and WiFi NVRAM."
