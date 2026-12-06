#!/bin/sh
# Downloads the AIC8800D80 Wi-Fi firmware and Bluetooth patches that the
# dram-aic-boot program loads into the chip, from Radxa's aic8800 package at
# a pinned commit, into aic-fw/ (git-ignored), and checks their hashes.
#
# The files are AIC's binary firmware as Radxa ships it with its Linux
# driver (https://github.com/radxa-pkg/aic8800); they are not part of this
# repository. Only the U02/U03 (not H) set is fetched.
set -eu

commit=5562c254b0231be34588dc608ec28c4f1d613285
base=https://raw.githubusercontent.com/radxa-pkg/aic8800/$commit/src/SDIO/driver_fw/fw/aic8800D80

dir=$(dirname "$0")/../aic-fw
mkdir -p "$dir"
while read -r sha256 name; do
  curl -fsSL "$base/$name" -o "$dir/$name.part"
  actual=$(sha256sum "$dir/$name.part" | cut -d' ' -f1)
  if [ "$actual" != "$sha256" ]; then
    rm -f "$dir/$name.part"
    echo "fetch-aic-firmware: $name has SHA-256 $actual, expected $sha256" >&2
    exit 1
  fi
  mv "$dir/$name.part" "$dir/$name"
  echo "aic-fw/$name"
done <<'LIST'
9decb77435b7e9713e33e32da483d683b7329ed93b672b2d1b134031d7da5f67 fw_patch_table_8800d80_u02.bin
a526cbd02fcdc495f049f3ad6b5933cb08cd984b16790c716a060d582fee1a56 fw_adid_8800d80_u02.bin
f0e2f5bbc17bc327ca7f1574ff55370dfd863d931514347bb4abc18a74f6218f fw_patch_8800d80_u02.bin
ca738f5ea5aca6021c4f48b60ff35e835dfdaf072a8490e3ba8ba0a42440e3e5 fw_patch_8800d80_u02_ext0.bin
d2c7b7ac0bf8682c976c0c2da34f204c9b2f1ef8821252c6348a3016bd638f24 fmacfw_8800d80_u02.bin
LIST
