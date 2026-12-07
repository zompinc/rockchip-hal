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
