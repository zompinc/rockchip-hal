# The loader's USB protocol on the Radxa

The resident loader ([loader.md](loader.md)) and `rockchip-run` speak the protocol in ab-boot's `ab-boot-loader` crate, which the other HALs' loaders speak too. Its [PROTOCOL.md](https://github.com/zompinc/ab-boot/blob/master/loader/PROTOCOL.md) has every byte. The crate has the header, the replies and the command parser for the loader, the slot store with its `BUSY` replies, and the client `rockchip-run` uses. This page has what the Radxa ZERO 3W adds.

| What                         | On the Radxa                                                                                           |
| ---------------------------- | ------------------------------------------------------------------------------------------------------ |
| USB serial number            | `rockchip-hal-loader`                                                                                  |
| Endpoints                    | notification `0x81`, bulk `0x02` OUT and `0x82` IN (`src/usb/serial.rs`)                               |
| Board ID in `HELLO`          | `RZ3W` (`loader::BOARD`)                                                                               |
| Memory `WRITE` may use       | DRAM `0` to `0x3F000000`, below the loader; system SRAM `0xFDCC1000` to `0xFDCD0000` (`loader::AREAS`) |
| Where slot images are staged | `0x20000000` (`slots::STAGING`)                                                                        |
| Slot layout                  | `slots::LAYOUT`: the boot log at 8 and 12 MiB, slots at 16 and 48 MiB of the SD card                   |
| Watchdog for a slot          | 11.2 s                                                                                                 |
| Store speed                  | a 6.3 MB image in 3.0 s, with two `BUSY` replies                                                       |

`dram-loader` implements the crate's `Memory` with raw pointers into those areas, keeping what was written so it can clean it from the caches before `RUN`.

## Hand-back

The call recorder's device ([call-recorder's `app::device`](https://github.com/zompinc/call-recorder/blob/master/app/src/device.rs)) carries the hand-back interface as interface 3. [usb-drivers' `usb-hand-back`](https://github.com/zompinc/usb-drivers/tree/master/crates/usb-hand-back) builds its descriptors (the vendor interface, the BOS and the Microsoft OS 2.0 set) and answers the request; `tools/rockchip-run/src/hand_back.rs` sends it.

Coming back to the loader is not a chip reset here: core 0 restarts through `RMR_EL3` into a trampoline in the PMU SRAM that jumps to the loader (`loader::exit`). A word in the PMU SRAM (`loader::set_slot_boot`) tells the loader whether the program came from a slot, and so whether to boot a slot after 3 s or wait for the PC.
