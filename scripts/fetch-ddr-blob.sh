#!/bin/sh
# Downloads Rockchip's RK3566 DDR init blob from rkbin, at a pinned commit,
# into rkbin/ (git-ignored), and checks its hash. rockchip-run sends it to the
# boot ROM before any program that runs in DRAM.
#
# The blob is closed source under Rockchip's rkbin license (rkbin/LICENSE
# after the download), which allows use and redistribution but forbids
# decompiling or disassembling it.
set -eu

commit=3e288fe814e059dd06833495f845cab04ac20a5c
name=rk3566_ddr_1056MHz_v1.26.bin
sha256=9966c21aadf00737ccecc2fad6fe3c902ff26956433029f70dfd759d4f60616a
base=https://raw.githubusercontent.com/rockchip-linux/rkbin/$commit

dir=$(dirname "$0")/../rkbin
mkdir -p "$dir"
curl -fsSL "$base/LICENSE" -o "$dir/LICENSE"
curl -fsSL "$base/bin/rk35/$name" -o "$dir/$name.part"
actual=$(sha256sum "$dir/$name.part" | cut -d' ' -f1)
if [ "$actual" != "$sha256" ]; then
  rm -f "$dir/$name.part"
  echo "fetch-ddr-blob: $name has SHA-256 $actual, expected $sha256" >&2
  exit 1
fi
mv "$dir/$name.part" "$dir/$name"
echo "rkbin/$name"
