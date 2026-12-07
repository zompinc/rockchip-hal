# rockchip-hal

Bare-metal Rust drivers for the Rockchip RK3566 (4 x Cortex-A55) on the Radxa ZERO 3W, no Linux. It is the Rockchip counterpart to [rpi-hal](https://github.com/zompinc/rpi-hal) and [sunxi-hal](https://github.com/zompinc/sunxi-hal): the goal is a board that boots in well under a second and runs the Wi-Fi, Bluetooth Classic and USB device sides of a wireless Android Auto dongle.

[docs/feasibility.md](docs/feasibility.md) weighs the hard parts (the AIC8800D80 radio and the DWC3 USB controller) and sets the first checkpoint.

## Status

| Piece                                           | State                                                                                       |
| ----------------------------------------------- | ------------------------------------------------------------------------------------------- |
| Boot (`_start`, linker script)                  | Runs on the board                                                                           |
| Pin mux, UART2 console, generic timer           | Runs on the board                                                                           |
| Chip reset (CRU), RK817 restart and power cycle | All work, but MaskROM then hangs: only a PC hibernate helps                                 |
| MaskROM loader (`rockchip-run`)                 | Runs on the board                                                                           |
| Resident USB loader (`dram-loader`)             | Runs on the board: a hibernate per power-up, not per run ([docs/loader.md](docs/loader.md)) |
| DRAM (Rockchip DDR blob)                        | Runs on the board                                                                           |
| MMU, GICv3                                      | Run on the board: caches on; UART1 receive interrupt                                        |
| SD/MMC host, SDIO (CMD52, CMD53 on 4 bits)      | Runs on the board: reads the radio's id and CIS                                             |
| Wi-Fi (AIC8800D80)                              | Scans; access point, open or WPA2, a phone joins and pings                                  |
| Bluetooth (AIC8800D80)                          | Classic host stack; a phone pairs (`dram-bt-host`)                                          |
| USB device (DWC3)                               | A serial port the PC enumerates and echoes through ([docs/usb.md](docs/usb.md))             |
| Linux from RAM (`rockchip-run --linux`)         | Boots ramroot's Radxa kernel to a shell; Wi-Fi scans                                        |

Programs run in the 64 KiB system SRAM (up to 52 KiB of program, `link.x`), loaded by the boot ROM in place of Rockchip's DDR init blob, or in DRAM (`link-dram.x`, programs named `dram-*`), loaded after the blob has set DRAM up. Either way they start in AArch64 on core 0 at EL3 with the MMU off.

## Hardware notes

- The RK3566 is a cut-down RK3568; U-Boot and Linux share their code between the two, and its MaskROM device is `2207:350a`, as the RK3568's.
- Console: UART2 (m0 pins) on GPIO0_D1 (TX) and GPIO0_D0 (RX), pins 8 and 10 of the 40-pin header; GND on pin 6. 115,200 baud, 8N1 (Rockchip's own blobs print at 1,500,000).
- The ZERO 3W has no eMMC: with no SD card the boot ROM finds nothing to boot and enters MaskROM mode, a USB device on the OTG USB-C port.
- Wi-Fi and Bluetooth: a Radxa Wireless Module D8 (Aicsemi AIC8800D80). Wi-Fi on SDIO (sdmmc1), Bluetooth HCI on UART1 with RTS/CTS.

## Setup

Needs Rust with the bare-metal target and `cargo-binutils`, plus the `rockchip-run` host tool:

```sh
rustup target add aarch64-unknown-none-softfloat
rustup component add llvm-tools
cargo install cargo-binutils
(cd tools/rockchip-run && cargo install --path .)
pnpm install   # pre-commit hook
```

Wire a 3.3 V USB-UART adapter to the header: its RX to pin 8, TX to pin 10, GND to pin 6. Any adapter that manages 115,200 baud will do. Connect the board's OTG USB-C port to the PC.

### WinUSB for MaskROM (Windows, once)

With the SD card out, the board powers up in MaskROM mode and the PC sees a USB device `2207:350a` with no driver. Bind WinUSB to it once with [Zadig](https://zadig.akeo.ie/) (Options, List All Devices). `rockchip-run` talks to it through `nusb`, with no libusb, rkdeveloptool or Rockchip driver needed.

## Run programs over MaskROM

`cargo run` builds a program in `firmware/`, has the boot ROM load and run it, and shows the console:

```sh
cargo run --release --bin hello
cargo run --release --bin hello -- --until "tick 3"
```

Programs that run in DRAM need Rockchip's DDR init blob, which the runner sends first. It is closed source under the rkbin license (use and redistribution allowed, disassembly not), so it is not in this repository; fetch it once into `rkbin/`, pinned and hash-checked:

```sh
sh scripts/fetch-rkbin.sh
cargo run --release --bin dram-hello -- --until "dram:"
```

`rockchip-run` (cargo's runner for the board's target) needs the board's boot ROM ready in MaskROM mode. It checks by having the boot ROM run a program that only returns, since the board stays on USB while a program runs. If the boot ROM is not ready, the runner runs the command in `ROCKCHIP_POWER_CYCLE`, which must cut the board's USB power (for example a switchable hub's command line); resetting the chip from software brings the boot ROM back unable to run code. The console port comes from `--port`, `ROCKCHIP_PORT`, or the only USB serial port present. Console lines are timed from the start of the program's upload. With `--until`, it exits 0 on the first line containing one of the `|`-separated texts, not followed by a letter or digit (so `tick 2` does not match `tick 20`), and 1 after `--timeout` seconds (default 30).

### Wi-Fi access point

`dram-wifi-ap` boots the radio's firmware and starts a network, `rockchip-hal` on channel 11, for two minutes. It answers a phone's authentication and association itself, leases it 192.168.4.2 over DHCP, and answers ARP and ping for its own 192.168.4.1. The radio firmware comes from Radxa's packages, fetched once:

```sh
sh scripts/fetch-aic-firmware.sh
AP_PASSPHRASE=<8-63 characters> cargo run --release --features aic-firmware,wpa --bin dram-wifi-ap -- --until "wifi-ap: done" --timeout 300
```

With `AP_PASSPHRASE` set at build time the network is WPA2-Personal (CCMP), and the board runs the four-way handshake (`wpa` feature); without it, the network is open. The handshake's nonces and group key are hashed from the SoC's random number generator and the timer. That generator is measurably biased on the RK3566 (mainline Linux leaves it disabled), so treat the network as a test network.

### Linux from RAM

`rockchip-run --linux` boots Linux over MaskROM, with nothing on the SD card: the kernel, device tree and initramfs that [ramroot](https://github.com/zompinc/ramroot) makes from Radxa's Debian image (rsdk b1). It sends `dram-linux-boot` with them and Rockchip's BL31 (Arm Trusted Firmware, fetched by `scripts/fetch-rkbin.sh`) appended; `dram-linux-boot` puts each in place and enters BL31, which enters the kernel at EL2. There is no U-Boot, so `rockchip-run` makes the device tree changes U-Boot would: `/memory`, `/chosen` (command line and initramfs), and the console rate.

```sh
cargo install --git https://github.com/zompinc/ramroot
ramroot build --board radxa-zero3 <rsdk b1 .img> <dir>
cargo run --release --bin dram-linux-boot -- --linux <dir> --until "RAMROOT ready" --timeout 120
```

The console is Rockchip's FIQ debugger on UART2 (`ttyFIQ0`), at 115,200 baud: Radxa's 1,500,000 is past many USB serial adapters, so `rockchip-run` changes it in the command line and the device tree. BL31 still prints its own few lines at 1,500,000. `--input FILE --input-after TEXT` types the file's lines into the console once a line contains `TEXT`, for commands to the shell. The layout in DRAM is in `tools/rockchip-run/src/linux.rs`.

The library is the crate at the root; the programs are the `rockchip-hal-firmware` package in `firmware/`, which stamps their version from git (`version.json`) and prints it at boot.

The library's unit tests run on the PC, without the runtime and its assembly:

```sh
cargo test -p rockchip-hal --lib --no-default-features --features wpa,usb-device,usb-host --target x86_64-pc-windows-msvc
```
