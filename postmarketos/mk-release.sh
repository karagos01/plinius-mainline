#!/bin/sh
# Build the files of a postmarketOS release for the Volla Phone Plinius:
#
#   boot-uboot.img          U-Boot, goes to boot_a
#   boot.img                postmarketOS kernel + initramfs, goes to boot_b
#   pmos.simg.zst           postmarketOS disk image with its boot and root
#                           partitions (sparse, zstd), goes to userdata; the
#                           initramfs finds the partitions inside it
#   SHA256SUMS
#
# The packages must be built first (README.md, "Build and run"). The image
# is a fresh `pmbootstrap install`: user "user", password 6878 unless
# PASSWORD is set; it contains no data of the phone it was built on (the
# modem and WiFi NVRAM are imported on the first boot by plinius-nvram).
#
#   usage: mk-release.sh OUTDIR
#   env:   PMBOOTSTRAP (default: pmbootstrap), PASSWORD, UBOOT_IMG
#          (default: out/boot-uboot.img of the top-level checkout)
set -eu

[ $# -eq 1 ] || { echo "usage: $0 OUTDIR" >&2; exit 2; }
OUT=$1
HERE=$(cd "$(dirname "$0")" && pwd)
PMB=${PMBOOTSTRAP:-pmbootstrap}
UBOOT_IMG=${UBOOT_IMG:-$HERE/../../out/boot-uboot.img}

for t in img2simg zstd sha256sum; do
	command -v $t >/dev/null || { echo "$t not found" >&2; exit 1; }
done
[ -f "$UBOOT_IMG" ] || { echo "no $UBOOT_IMG: run scripts/build.sh uboot" >&2; exit 1; }
[ "$($PMB config device)" = volla-plinius ] ||
	{ echo "pmbootstrap config device is not volla-plinius" >&2; exit 1; }
[ "$($PMB config service_manager)" = openrc ] ||
	{ echo "pmbootstrap config service_manager is not openrc (Phosh defaults to systemd)" >&2; exit 1; }
[ "$($PMB config ssh_keys)" = False ] ||
	{ echo "pmbootstrap config ssh_keys is on: the image would carry your keys" >&2; exit 1; }

mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
EXP=$OUT/.export
rm -rf "$EXP"

# a fresh rootfs chroot, so nothing installed by hand ends up in the image
$PMB -y zap
$PMB install --password "${PASSWORD:-6878}"
$PMB export "$EXP"

img2simg "$EXP/volla-plinius.img" "$OUT/pmos.simg"
rm -f "$OUT/pmos.simg.zst"
zstd -q -T0 -19 --rm "$OUT/pmos.simg"
cp -L "$EXP/boot.img" "$OUT/boot.img"
cp "$UBOOT_IMG" "$OUT/boot-uboot.img"
cp "$HERE/flash.sh" "$OUT/flash.sh"
rm -rf "$EXP"

cd "$OUT"
sha256sum boot-uboot.img boot.img pmos.simg.zst flash.sh > SHA256SUMS
ls -l "$OUT"
