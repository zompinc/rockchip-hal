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
1. Run the same command again with the program still ticking. The runner finds the boot ROM busy and stops, asking for the board's power to be cut (or runs `ROCKCHIP_POWER_CYCLE`). (Until 2026-12-06 the runner asked the program to reset the chip instead; that never gave a usable boot ROM, see the results.)

## Second bench session: DRAM and the Wi-Fi module's SDIO identity

Start each run from a fresh boot ROM (hibernate the PC; replugging does not work, see the 2026-12-06 results), since the reset back into MaskROM does not work yet. With a second USB serial port present, name the console's: `ROCKCHIP_PORT=COM3`.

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
- Getting back into a usable MaskROM without cutting USB power fails every way tried, over 11 power cycles (hibernating the PC, assumed then to cut USB power, but see the correction below; the PC woke itself by wake-on-LAN from the router). After each of these the board leaves USB and comes back as `2207:350a`, high speed, within 2-10 s, and Windows enumerates it afresh, but the boot ROM never runs the first upload: the last transfer never completes, even for a program that is only `ret`, and the boot ROM then stalls every request.
  - CRU `GLB_SRST_FST`, with nothing else touched since power-up, and with `OS_REG0` = `0xEF08A53C` (U-Boot's `BOOT_BROM_DOWNLOAD`, which brings the board back in 2.6 s instead of 5-15 s).
  - RK817 restart (`rk817::restart`) and RK817 power-off with its RTC alarm powering it back on 5 s later (`rk817::power_cycle`, `pmic-cycle`): both a full power-up of the SoC, USB's 5 V aside. Plain `DEV_OFF` stays off until USB power goes.
  - The first upload as 0x471, 0x472, or RC4-scrambled.
- On a cold board the `ret` probe returns in 0.01 s, and a second 0x471 upload after it is taken and runs: the boot ROM takes any number of programs that return.
- Cutting USB power recovered the board 10 times out of 11. The exception: the board had been turned off with `DEV_OFF` when the power went, and came back hung; the next power cut recovered it. Whatever outlives the power cut is unknown; the USB serial adapter, still powered through the hibernation, feeding the board through UART2's receive pin is a suspect.
- So hands-off runs need USB power switched from outside: a hub with per-port power switching.
- Correction, 2026-12-06 morning: the board's LED stayed lit through a whole hibernation, so the PC probably never cut the board's 5 V (or the USB serial adapter kept it partly powered). What revived the boot ROM is then something else in the hibernate and resume cycle, perhaps the host controller resetting the port.
- Replugging, 2026-12-06 later: unplugging the board does not revive it after all. Every replug left the boot ROM hung: two ports of one host controller, a second controller, a powered hub (which also cuts its ports' power when its upstream cable connects), 60 s unplugged, and the USB serial adapter disconnected (its 5 V wire was never connected). A USB capture (USBPcap) of a replug shows why: the boot ROM answers the device, configuration and full configuration descriptor reads within 1 ms, then never answers Windows' next request, a standard `GET_STATUS` (2 bytes); Windows cancels it after 5 s, `SET_CONFIGURATION` takes another 5 s, and the runner's first upload request later times out. So the hang comes during Windows' own enumeration, before the runner sends anything, which also explains the failed in-board resets above. Once hung, the boot ROM ignores later USB resets: after a port cycle from Windows (`IOCTL_USB_HUB_CYCLE_PORT`) it never comes back on USB. Hibernating the PC with the board on the original port still revives it (twice more today); on a USB-C port of the second controller the board did not come back from a hibernation. Untested guess: replugs enumerate within a second of power-up, while the boot ROM may still be busy; a hibernation leaves the board powered long before Windows enumerates it again. Testing that needs power without data for a while, then data. Separately, Rockchip's `Rockusb` driver package bound itself to the board on every new port in place of WinUSB; removing it (`pnputil /delete-driver`) leaves WinUSB.
- The runner now checks the boot ROM is ready by having it run a `ret` program (`MaskRom::ping`): on a cold board it passes and `hello` and `dram-hello` (ping, DDR blob, then 0x472) run; with `hello` still running, the next run is refused at once instead of hanging. The boot ROM ends a 0x472 transfer before calling the DRAM program, unlike 0x471, whose transfer ends only when the code returns. On Windows a last transfer that times out after all its data went reports success, so the runner times it instead.
- `sdio-cmd53` (2026-12-06): on the 4-bit bus, CMD53 reads of the common CIS match CMD52's at 400 kHz and 12 MHz, for 64 and 13 bytes and for 2 blocks of 32, and function 1 enables and reports ready. On the 1-bit bus every CMD53 read fails with a data CRC and end-bit error (`RINTSTS` `0x8088`), with SDMMC1's drive phase at its reset 180 degrees or at Linux's 90; not investigated further, since the 4-bit bus is the one to use.
- `aic-rev` (2026-12-06): the AIC8800D80's boot ROM answers a memory-read message on the first try. Function 1 reports 4 free buffers; the word at `0x40500000` is `0xfb078820`, revision 7 (U03), not an H chip, so it takes the `_u02` firmware files.
- `dram-aic-boot` (2026-12-06, after `sh scripts/fetch-aic-firmware.sh`; `cargo run --release --features aic-firmware --bin dram-aic-boot -- --until "aic-boot:"`): the first run boots the firmware. The patch table puts the `patch` file at `0x1e0000` and its one extra patch at `0x20b43c`, and lists 140 words; all of it and the 341 KB Wi-Fi image go over in 0.9 s. Start-app status 0, function 1 register 1 reads `0x10` (awake) after the wake write, and the firmware answers `MM_VERSION_REQ` with LMAC version `0x06090101`, which the boot ROM cannot.
- `dram-wifi-scan` (2026-12-06): the firmware takes the whole Linux start-up sequence (stack start, RF calibration about 1 s, MAC address `cc:c8:37:3d:17:88`, reset, ME config, channels, start, station interface 0) and runs active scans of channels 1-13 (30-50 ms each, `MM_CHANNEL_SURVEY_IND` per channel, end status 0), but finds nothing: no `SCANU_RESULT_IND`, no received frames, noise about -100 dBm, channels busy 0-6 ms in total. The same with Bluetooth coexistence and the TX power table added. The receive path hears nothing; next suspect is the antenna.
- `dram-bt-probe` (2026-12-06; `cargo run --release --features aic-firmware --bin dram-bt-probe -- --until "bt-probe: done|bt-probe: failed"`): after the module boot, the Bluetooth controller answers H4 on UART1 at 1.5 Mbaud with RTS/CTS on the first try, with `BT_REG_ON` (`GPIO0_C1`) driven high alongside `WL_REG_ON` and no vendor command first. It sends nothing before Reset. Read Local Version: HCI and LMP 13 (5.4), revision and subversion `0x000b`, manufacturer `0x0b3b`. `BD_ADDR` `cc:c8:37:3c:9e:13`. A 5 s general inquiry with RSSI completes with status 0 and no results; with no antenna attached, as for the Wi-Fi scan.
