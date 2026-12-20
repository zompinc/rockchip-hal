# USB device (OTG port)

The OTG USB-C port is a Synopsys DWC3 (`DWC_usb3` 3.00a, `GSNPSID` `0x5533300a`) at `0xfcc00000`, high speed only, behind an INNO USB2 PHY at `0xfe8a0000` whose GRF is at `0xfdca0000`. [`src/usb.rs`](../src/usb.rs) runs it in device mode through [ferrix](https://github.com/ferrix-os/ferrix)'s DWC3 driver (`ferrix-dwc3`, MIT, pinned to a commit), which is logic over three traits: the registers, the memory the controller reads and writes, and a clock. This crate implements them for the RK3566.

## Taking over from the boot ROM

In MaskROM mode the boot ROM's own USB device (`2207:350a`) is still running when a program starts: run bit set, connected at high speed with an address from the PC, its event buffer at `0xfdcc0320` in SRAM. ferrix's driver only takes over a stopped controller, so `usb::stop_boot_rom_device` clears the run bit, acknowledges the events the controller writes while stopping and waits for `DSTS.DEVCTRLHLT`. The driver then resets the core and starts its own device. No CRU reset, PHY or GRF write was needed.

The PHY already senses the PC: `USB2PHY_GRF + 0xc0` reads bvalid (VBUS) and iddig (the ID pin floating, so device mode) set, in the boot ROM's state and in Linux's. Nothing overrides them.

## Registers: the boot ROM and Linux

From `usb-regs` (the boot ROM's state, nothing written) and Linux's debugfs (`usb/fcc00000.usb/regdump` and the GRF regmaps) after ramroot's Radxa kernel probed the controller in device mode, with no gadget bound. Equal registers are left out, among them `GSBUSCFG0`/`1`, `GCTL` (`0x30c12004`, device mode), `GSNPSID`, `GUSB2PHYCFG(0)` (`0x00101408`) and the FIFO sizes.

| Register             | Boot ROM     | Linux        | Note                                                               |
| -------------------- | ------------ | ------------ | ------------------------------------------------------------------ |
| `DCTL`               | `0x80000a00` | `0x00f00000` | the boot ROM's device runs                                         |
| `DCFG`               | `0x00480820` | `0x00080804` | the boot ROM's has address 4, high speed                           |
| `GEVNTADRLO(0)`      | `0xfdcc0320` | `0x05b2b000` | the boot ROM's event buffer is in SRAM                             |
| `GUSB3PIPECTL(0)`    | `0x010e0002` | `0x110a0002` |                                                                    |
| `GUCTL1`             | `0x0404018a` | `0x9507018a` | Linux's quirks                                                     |
| `USB2PHY_GRF + 0x00` | `0x00000c52` | `0x00000c00` |                                                                    |
| `USB2PHY_GRF + 0x08` | `0x0000c000` | `0`          |                                                                    |
| `USB2PHY_GRF + 0x0c` | `0x00000019` | `0x00008019` |                                                                    |
| `USB2PHY_GRF + 0x48` | `0x00030100` | `0x000f4240` |                                                                    |
| `USB2PHY_GRF + 0x80` | `0`          | `0x00000034` | Linux's VBUS and ID interrupts                                     |
| `USB2PHY_GRF + 0xc0` | `0x00737644` | `0x00384644` | status: bvalid and iddig set in both                               |
| `PIPE_GRF + 0x104`   | `0x00001100` | `0x00000181` | likely Linux turning the USB 3 port off; not needed for high speed |

## Running it

```sh
cargo run --release --features usb --bin dram-usb-serial -- --until "usb-serial: done|usb-serial: failed" --timeout 150
```

The PC sees `1209:0010` ("rockchip-hal console", made by "Zomp"): a composite device whose one function is a CDC-ACM serial port, which Windows binds to its own `usbser` driver. `1209:0010` is one of [pid.codes](https://pid.codes)' test IDs, free for any project to use while it develops; a product would need an ID of its own. The function is `usb::serial::SerialPort`, adapted from ferrix's, whose chapter 9 handling it reuses. The program echoes what the port receives for two minutes, then stops the controller. Windows lists the port as "USB Serial Device (COMn)"; the board's console stays on UART2.

After a run of `dram-usb-serial`, the next hibernate once left the boot ROM unable to run code, as after a Linux boot; the second brought it back (once, 2026-12-07).

## The host port and Android Open Accessory

The ZERO 3W's second USB-C port belongs to a second DWC3, `usbhost` at `0xfd000000`, which Linux runs in host mode over USB2 PHY 0's host port and, for USB 3, combo PHY 0. The boot ROM leaves it powered (the pipe domain), clocked (`CRU_CLKGATE_CON10`) and out of reset, but in device mode (`GCTL` `0x30c12004`), with its USB 3 port on (`PIPE_GRF + 0x144` `0x1100`). The PHY's host port is already as Linux sets it (`USB2PHY_GRF + 0x04` `0x1d2`, suspend controlled by the controller). `usb-host-regs` prints all this, reading the controller only once its power, clocks and reset allow it.

`usb_host::power_up` turns the USB 3 port off (`0x0181`, as Linux does on the OTG controller), resets the core into host mode and sets `GUSB2PHYCFG` for the PHY's 16-bit UTMI (PHYIF 1, turnaround 5, Linux's `utmi_wide`; out of reset it is set for 8 bits, and every transaction failed). It also shrinks the DDR firewall's region 0 (`0xfe200000`) to one unused 128 KiB block at 64 MiB, above the programs' stack (TF-A's `sgrf_init` shrinks it to the first 1 MiB, but a program's own buffers are there): the boot ROM leaves it over all of DRAM as secure, and the controller, a non-secure master, got a bus error (`GBUSERRADDR`) on its first DMA, halting with `USBSTS` HSE and HCE. A full-speed mouse (`3554:f55e`) enumerates with both fixes, on 2026-12-08.

The host port's CC pins belong to an ET7301B (an FUSB302 work-alike, U6 on sheet 17 of the V1.11 schematic) at `0x22` on I2C3's M1 pins; the power port's have plain 5.1 kΩ pull-downs. The ET7301B powers up with its pull-downs on, so the port says it is a device: a phone plugged in makes itself the host (the T90 did), and a hub waits. `typec::source` switches it to its pull-ups (Rp), as a host's port; with nothing plugged in both pins then read above 2.65 V. VBUS is always on (U11's enable is tied high), 4.6 to 5 V from the PC. The pull-ups advertise 1.5 A: with the default USB current the T90 makes itself the source and host on this port (it is a sink and device on a PC), and it turns sink only when the CC pins open for a moment and come back with 1.5 A. So `source` opens them for 1 s first, unless the controller already advertises 1.5 A: it keeps its registers while the board has power, and the device chose its role then. The ET7301B's pull-ups are weaker than the FUSB302's: into the T90's Rd, `HOST_CUR` 01 reads 0.42 V, 10 (the FUSB302's 1.5 A) only 0.59 V, which a sink still takes as default current, and 11 0.92 V, the 1.5 A level, so `source` sets 11 (measured with `dram-typec-probe`, which reads the CC pins through the controller's comparator). After a detach the T90 does not always come up as the device: once it connected and failed its first transfer, and once it turned host again about 1 s after attaching. So when nothing has been set up on the port 5 s after start, `dram-usb-host` detaches again (`typec::detach`), at most three times; from a T90 that came up as the host it needed one. An I2C3 write that follows a read must clear `MRXADDR` first: the read leaves its address marked valid, and the write's START is then sometimes never sent.

The Melelink hub (VIA Labs `2109:2817`/`2824` and two Terminus `1a40:0801` hubs, with an ASIX AX88179 `0b95:1790` Gigabit Ethernet adapter) still does not attach to the board, with or without its charger, even plugged in while the board presents Rp. It works on a PC's USB-A port through an A-to-C cable and on the T90. Its upstream port pulls CC up by itself at times, so it acts as a dual-role port; why it does not settle as a device on the board's Rp is not known. Not tried yet: a USB-A hop (C-to-A adapter, then an A-to-C cable). the xHCI driver is ferrix's (`ferrix-usb-host`, MIT, the same pinned commit as the device driver), with one USB 2 root port. It does no cache maintenance, so its memory (416 KiB here) is the 2 MiB of DRAM below the resident loader that `mmu::enable` maps uncached (`dram::UNCACHED`).

`dram-usb-host` watches the port for two minutes. Whatever is plugged in, it enumerates, hubs and what is behind them included (ferrix's hub requests; ports polled every 100 ms, routes and transaction translators as ferrix's bus sets them), and prints each device's interfaces; an Android device it asks for Android Open Accessory mode (`aoa`): `GET_PROTOCOL`, the identity strings (made by "Zomp", model "rockchip-hal"), then `START`. The device then comes back as `18d1:2d00` or `2d01`, and the program writes a greeting to its bulk OUT endpoint and prints the first answer; then the program ends. With no app on the device that takes the accessory, Android offers the repository's URL instead, and nothing answers.

The app is `android/aoa-echo`: it matches the board's identity, opens the accessory and writes back what it reads, prefixed with `echo: `, logging under the tag `AoaEcho`. `scripts/build-aoa-echo.sh` builds it with the SDK's own tools (no Gradle) into `target/aoa-echo/aoa-echo.apk`; install it with `adb install -r`. The first time the board shows up, Android asks whether to open the app for it; the board offers its greeting for a minute meanwhile. `scripts/aoa-test.sh` runs the whole test: with `ADB_SERIAL` set to the device's adb serial over Wi-Fi (its USB is the board's), it starts the app, runs `dram-usb-host`, taps OK on that question, and prints `aoa-test: PASS` when the echo comes back.

VBUS never drops between runs, so the device sees no unplug and is still an accessory when the next run starts. The board then sends `START` again; Android leaves the bus twice, and the link to its first comeback fails, so the board waits for the second. The app must close the accessory as soon as it goes (on `USB_ACCESSORY_DETACHED`, and when a read ends): while any app holds it open, Android ignores the next `START`, until that app is stopped.

```sh
cargo run --release --features usb --bin dram-usb-host -- --until "usb-host: done|usb-host: failed" --timeout 150
```

The board runs from the PC's USB port. The device tree names no switchable regulator for the host port, so its VBUS is likely the same 5 V, and a phone that charges from it would add its draw to the PC port's; not measured.

## USB audio earphones on the host port

`uac::Headset` reads a USB Audio Class 2.0 device's configuration, every alternate setting of it: the audio control interface's clock sources, terminals and feature units, and for each direction the first streaming setting with 16-bit samples. `uac` also has the class requests to set a clock's rate and a feature unit's mute, and `SET_INTERFACE`. ferrix's xHCI driver moves the samples on isochronous endpoints (`open_iso`, `iso_write`, `iso_read`), which are on its `feature/xhci-isochronous` branch and not published yet.

```sh
cargo run --release --features usb --bin dram-usb-earphones -- --until "usb-earphones: done|usb-earphones: failed" --timeout 90
```

`dram-usb-earphones` waits for a device on the host port, sets both clocks to 48 kHz, unmutes both paths, opens both endpoints and selects their alternate settings. It then plays a 1 kHz tone at -30 dBFS into the earpiece for 20 s and reads the microphone. Each second it prints the packets each way, the intervals missed, and the microphone's peak, RMS and mean in 16-bit counts.

The call recorder's earphones (LUDOS USB-C, `3302:3b77`, high speed): a microphone on interface 1, alternate setting 1 (isochronous IN `0x83`, 24 bytes, stereo 16-bit), and an earpiece on interface 2, alternate settings 1 to 9 (isochronous OUT `0x03`; setting 1 is 16-bit stereo, 48 bytes). Both endpoints are synchronous and run every microframe, so the host's frames pace them, six frames each at 48 kHz, with no feedback. Each path has its own programmable clock source (1 and 2) and a feature unit with mute and volume (4 and 7). A HID interface (3) carries the buttons.

On 2026-12-14 `dram-usb-earphones` moved 8000 packets a second each way for 20 s: 160031 out with nothing missed, 160024 in with 1 interval missed at the start. Both clocks read back 48000 Hz. The microphone in a quiet room read an RMS of about 73 (-53 dBFS) with a mean of about 63, the DC offset the call recorder's Linux prototype also filters out.

`dram-call-bridge`, since moved to [call-recorder](https://github.com/zompinc/call-recorder), joins the two sides: the board is a USB headset on the OTG port and drives the earphones on the host port, and moves audio between them for two minutes. The microphone is averaged to mono, high-passed and raised by 12 dB. Feedback steers the downlink, and a repeated or skipped sample catches what feedback does not: Windows follows it only part of the way. Each 10 s it prints both buffers' levels, the feedback, and what was dropped, missed and slipped.

```sh
cargo run --release --features usb --bin dram-call-bridge -- --until "call-bridge: done|call-bridge: failed" --timeout 180
```

On 2026-12-14, with the PC as the phone, 90 s of a tone went through with neither buffer running dry and nothing dropped or missed.

## Booting from an SD card

`rockchip-run <elf> --sd-image FILE` writes a card image the boot ROM boots on its own: Rockchip's RKNS v2 header at sector 64 (as U-Boot's `rkcommon.c` writes it: SHA-256 over each image and the header), then the DDR blob and the program, which the boot ROM loads at the start of DRAM as in MaskROM mode. The checks matched the header of a Radxa OS card, byte for byte in format. Write the image to a card with nothing else on it; its first 64 sectors are zeros, so it also clears the partition table.

Booted so, the boot ROM never starts its USB, and the OTG port's device needs two things MaskROM mode had done for it (2026-12-14, `dram-usb-regs` against the table above):

- **The DDR firewall.** In MaskROM mode the OTG controller is evidently a secure master; from SD it is not, and with region 0 over the first 1 MiB, where a program's buffers are, its event writes failed: the PC saw a device attach that answered nothing ("USB device not recognized") and the program saw no event at all. Moving region 0 to an unused block fixed it.
- **The PHY's settings**, which `usb::set_up_phy` writes as the boot ROM leaves them: a 16-bit UTMI, the USB 3 clock domain run from the USB 2 PHY's clock (`GUCTL1` bit 26), the USB 3 port off. Not yet tested without them.

`dram-call-bridge` booted from a card in about a second and bridged the PC to the earphones as it does through the loader.

Swapping devices on the host port while the board runs hung the resident loader once (2026-12-14): its port stayed listed, and would not open. Plug and unplug on the host port with the board off.

## A USB audio headset

`usb::audio::Headset` is a USB Audio Class 2.0 function: what a phone sees when it is plugged into the call recorder. One mono 48 kHz 16-bit stream each way, each opened and closed by its interface's alternate setting: the downlink (isochronous OUT, asynchronous, with a feedback endpoint so the host follows the device's clock) and the uplink (isochronous IN). Its layout mirrors the Linux `f_uac2` gadget that worked with an Android phone in the call recorder's Linux prototype, without the feature units, and with headphone and microphone terminal types instead of a speaker, which Android classes as a headset. It needs ferrix's isochronous endpoints (`feature/dwc3-isochronous`), which are not published yet.

```sh
cargo run --release --features usb --bin dram-usb-audio -- --until "usb-audio: done|usb-audio: failed" --timeout 660
```

`dram-usb-audio` sends back what it hears: the PC plays into "Call Recorder" and records from it at once, and hears itself about 15 ms late. It prints the packets each way and the intervals missed each second, for ten minutes. A PC that makes the device its default audio input and output when it appears needs them put back afterwards.

On 2026-12-14 a Windows PC played a 1 kHz tone into it for 60 s and recorded it back through WDM-KS: every packet came back, 1000 a second each way at high speed, with nothing missed and no gap in the tone. Record through WDM-KS or exclusive WASAPI: Windows' shared-mode capture runs its voice processing, which faded the steady tone to silence within a second. The console's lines wait in a buffer and go out a byte at a time between USB events, because a line printed in one go took about 15 ms at 115,200 baud, longer than the 12 ms the rings hold, and the uplink lost 4 ms each second.
