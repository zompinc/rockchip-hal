# Manual tests

Checks that need a person at the board.

## First bench session: hello over MaskROM

Each step says what a failure points at. Results of the first run (2026-12-05) are at the end.

1. With the SD card out, power the board from the PC through the OTG USB-C port. A USB device `2207:350a` appears (Device Manager, or `Get-PnpDevice -PresentOnly | ? InstanceId -match 'VID_2207'`). If it does not, try the other USB-C port: only the OTG one carries MaskROM.
1. Bind WinUSB to it with Zadig, once.
1. `cargo run --release --bin hello -- --until "tick 3"` prints `rockchip-run: sent ... bytes`, then the hello line and three ticks.
   - Nothing on the console, and the USB device gone: the boot ROM took the program, but the console is wrong. Likely the UART2 clock is not the 24 MHz oscillator (`src/uart.rs`), or the pin mux (`src/grf.rs`).
   - Garbage on the console: the UART clock or baud rate; try the adapter at other rates to measure it.
   - The USB device stays and the transfer fails: the MaskROM framing (`tools/rockchip-run/src/maskrom.rs`).
   - The USB device stays, the transfer succeeds, nothing prints: the boot ROM may not jump to 0xfdcc1000 in AArch64, as `link.x` assumes.
1. The hello line reports EL3. Note the counter value on arrival: near zero means `timer::init` started the system counter itself; otherwise the boot ROM had.
1. Ticks arrive once a second. A clearly different rate means the counter is not 24 MHz.
1. Run the same command again with the program still ticking. The runner sends the reset request, the board resets into MaskROM (the CRU global reset), and the new run prints its hello line. If not, the reset in `src/cru.rs` did not take.

## Second bench session: DRAM and the Wi-Fi module's SDIO identity

Start each run from a power cycle (unplug USB-C 1 for a few seconds, or hibernate the PC), since the reset back into MaskROM does not work yet. With a second USB serial port present, name the console's: `ROCKCHIP_PORT=COM3`.

1. `sh scripts/fetch-ddr-blob.sh`, once.
1. `cargo run --release --bin dram-hello -- --until "dram:"` prints `DRAM set up by ...`, then the hello line with `running at 0x...` (a low address), `OS_REG2`/`3`, and `dram: N words ... read back`.
   - The runner reports that the blob did not return: the blob or the 0x471 path; it returned on 2026-12-05.
   - The program sent but nothing printed: the boot ROM may not load 0x472 code at address 0 (`link-dram.x`), as U-Boot's SPL for the RK3568 is linked.
   - `dram: FAILED at ...`: the DRAM, or its size (`dram::SIZE`, 1 GiB).
1. Power-cycle, then `cargo run --release --bin sdio-id -- --until "SDIO id|sdio-id:"` prints the controller's version, `rk817: id 0x817x, 32 kHz clock ...`, then the card's OCR, CCCR bytes and `SDIO id c8a1:0082 (AIC8800D80)`.
   - `rk817: Nack` or `Timeout`: I2C0's pins or clock (`grf::i2c0`, `cru::i2c0_clock`), or the RK817 is not at 0x20. The program goes on without the 32 kHz clock.
   - `Controller`: SDMMC1's clocks (`cru::sdmmc1_clock_24m`) or its reset.
   - `NoCard` (no answer to CMD5): `WL_REG_ON` (`GPIO0_C0`), or the pins or 1.8 V I/O domain (`grf::sdmmc1`).
   - Another id: the radio is not the AIC8800D80 the feasibility report assumes.

### Results, 2026-12-05

- Steps 1-5 pass: the board enters MaskROM on USB-C 1 (the port nearest the corner), WinUSB binds with Zadig, and hello prints at EL3 and ticks once a second. With no DDR blob run first, the counter reads 0 on arrival (`timer::init` starts it); after the blob it was already running.
- The boot ROM loads the program at 0xfdcc1000 but calls 0xfdcc1004, after the slot for a boot image's `RK33` magic; `_start` starts with a branch for that.
- UART2 is not on the 24 MHz oscillator after reset; `Uart2::new` selects it. The console runs at 115,200 because the bench adapter is an original CP2102.
- The boot ROM ends the last USB transfer only when the code returns: Rockchip's DDR blob returns, hello never does. It stays on USB as `2207:350a` while a program runs, so a present device does not mean an idle boot ROM.
- Step 6 fails. The chip resets (`cru::reset` first clears the OTG controller's `DCTL.RunStop`, so the PC sees the board leave), and the boot ROM comes back on USB after more than 5 s, but code it then loads hangs even where every wait has a limit. A power cycle is needed; hibernating the PC does it.

### Results, 2026-12-06

- `dram-hello` passes on its first run. The DDR blob returns in 0.11 s, the boot ROM runs the 0x472 program at address 0 as `link-dram.x` assumes, and 960 words from 64 MiB to 1 GiB, one a MiB, read back. The blob leaves `OS_REG2` = `0x1000e281` and `OS_REG3` = `0x30000001`.
- `sdio-id` passes on its first run: the RK817 answers as `0x8175` with its 32 kHz clock already on (so the step is a no-op on this board, kept as a guarantee), SDMMC1 is version `0x5342270a`, and the card answers CMD5 with OCR `0xa0ffff00` (ready, 2 functions), takes RCA `0x390b`, and its CIS gives `c8a1:0082`: the radio is the AIC8800D80.
- The runner's timestamps start once the last transfer ends, 2 s after a program that never returns starts, so a program's early lines all show `0.000`: they reflect when the PC read them, not when the board sent them.
