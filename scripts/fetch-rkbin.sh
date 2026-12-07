#!/bin/sh
# Downloads Rockchip's blobs from rkbin, at a pinned commit, into rkbin/
# (git-ignored), and checks their hashes:
#
# - the RK3566 DDR init blob, which rockchip-run sends to the boot ROM before
#   any program that runs in DRAM;
# - the RK3568 BL31 (Arm Trusted Firmware), which rockchip-run --linux loads
#   for dram-linux-boot to enter Linux through.
#
# They are closed source under Rockchip's rkbin license (rkbin/LICENSE after
# the download), which allows use and redistribution but forbids decompiling
# or disassembling them.
set -eu

commit=3e288fe814e059dd06833495f845cab04ac20a5c
base=https://raw.githubusercontent.com/rockchip-linux/rkbin/$commit

dir=$(dirname "$0")/../rkbin
mkdir -p "$dir"
curl -fsSL "$base/LICENSE" -o "$dir/LICENSE"

fetch() {
  name=$1
  sha256=$2
  curl -fsSL "$base/bin/rk35/$name" -o "$dir/$name.part"
  actual=$(sha256sum "$dir/$name.part" | cut -d' ' -f1)
  if [ "$actual" != "$sha256" ]; then
    rm -f "$dir/$name.part"
    echo "fetch-rkbin: $name has SHA-256 $actual, expected $sha256" >&2
    exit 1
  fi
  mv "$dir/$name.part" "$dir/$name"
  echo "rkbin/$name"
}

fetch rk3566_ddr_1056MHz_v1.26.bin 9966c21aadf00737ccecc2fad6fe3c902ff26956433029f70dfd759d4f60616a
fetch rk3568_bl31_v1.46.elf c81ac7e8e1fd727cf7f0db62a9aaea760bde2b270e34d98eb264a264b86df749
