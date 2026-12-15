# The loader's USB protocol

What the resident loader ([loader.md](loader.md)) and `rockchip-run` say to each other over USB, exactly enough to write either side for another board. Version 3. Numbers are little-endian.

The protocol is not the RK3566's: other HALs' loaders speak it too, with their own serial number and board ID, and its magic stays `RKL1` on every chip.

## USB identity

The loader is a CDC-ACM serial port, so Windows binds `usbser` with no driver to install:

- `1209:0010` (a pid.codes test ID), serial number `rockchip-hal-loader`. Another HAL's loader ends its serial number the same way (`sunxi-hal-loader`): the host takes a port with these IDs and a serial number ending in `-loader` for a loader, `HELLO` confirms it, and it never takes the console.
- Interface 0: communication class, notification endpoint `0x81` (interrupt, 16 bytes). Interface 1: data class, bulk `0x02` OUT and `0x82` IN, 512-byte packets at high speed.
- Line coding is accepted and ignored. DTR is not: the loader takes it dropping as the host closing the port, which it waits for after `RUN` and `BOOT`.

Programs the board runs use the same VID and PID under other serial numbers and classes (the headset's serial number is `rockchip-hal`), so the serial number is what says "loader".

## Framing

Each command is a 24-byte header, then, for `WRITE` only, its payload:

| Bytes | Field   | Meaning                                                                       |
| ----- | ------- | ----------------------------------------------------------------------------- |
| 0-3   | magic   | `RKL1`                                                                        |
| 4-7   | command | below                                                                         |
| 8-15  | address | a board address, `u64`                                                        |
| 16-19 | length  | the payload's bytes (`WRITE`), or the image's (`STORE`)                       |
| 20-23 | crc     | CRC-32 of the payload (IEEE, as gzip: reflected, `0xEDB88320`), 0 without one |

Each command gets one 16-byte reply: `RKL1`, a status (`u32`), a value (`u32`), then 4 bytes that are zero except in `HELLO`'s reply. A long command may send `BUSY` replies before it.

| Status | Name           | When                                                                  |
| ------ | -------------- | --------------------------------------------------------------------- |
| 0      | `OK`           |                                                                       |
| 1      | `BAD_MAGIC`    | the header did not start with `RKL1`                                  |
| 2      | `BAD_COMMAND`  | an unknown command                                                    |
| 3      | `OUT_OF_RANGE` | the address and length leave the memory programs may use              |
| 4      | `BAD_CRC`      | the payload's CRC did not match (the value is the CRC the loader got) |
| 5      | `STORE_FAILED` | the card write, its read-back, or the boot log failed                 |
| 6      | `BUSY`         | not an answer: the command is still running, and its reply follows    |

The loader reads a payload whose range is refused to its end before it replies `OUT_OF_RANGE`, so the stream stays in step. After `BAD_MAGIC` it expects the next byte to start a header; a host that gets one should close and reopen the port.

## Commands

| Code | Command | Address                | Length            | Reply value                      |
| ---- | ------- | ---------------------- | ----------------- | -------------------------------- |
| 1    | `HELLO` | 0                      | 0                 | the protocol version, 3          |
| 2    | `WRITE` | where the payload goes | payload bytes     | the payload's CRC                |
| 3    | `RUN`   | the entry point        | 0                 | 0                                |
| 4    | `STORE` | the image in DRAM      | the image's bytes | the slot's index, 0 (A) or 1 (B) |
| 5    | `BOOT`  | 0                      | 0                 | 0                                |

- **`HELLO`** is the handshake: a normal program never answers `RKL1`. Bytes 12-15 of its reply name the board in four ASCII bytes (`RZ3W`, the Radxa ZERO 3W), so the host knows where to stage a slot image and which layout to build it with. Version 1 had no `STORE` or `BOOT`, and versions before 3 have no board ID (zero there) and no `BUSY`; `rockchip-run` takes such a loader for a Radxa ZERO 3W, and refuses `STORE` and `BOOT` against version 1.
- **`WRITE`** puts the payload at the address. On the RK3566 the allowed ranges are DRAM below the loader (`0` to `0x3F000000`) and the system SRAM (`0xFDCC1000` to `0xFDCD0000`). `rockchip-run` sends a whole program as one `WRITE`, in 64 KiB pieces for the port's sake; the loader takes it as one stream.
- **`RUN`** replies, waits up to 0.5 s for the host to close the port (DTR dropping), stops its USB device, cleans what was written and its own memory from the caches, and jumps to the address with the MMU and caches off and `x0` = 0. The host should close the port as soon as it has the reply.
- **`STORE`** writes an image the host first sent with `WRITE` (at `slots::STAGING`, `0x20000000`) to the slot that is not confirmed, reads it back against its digest, and sets that slot to boot next on trial with 3 tries. While it works it sends `BUSY` at least once a second, with the bytes written so far as its value (the full length during the read-back), then the final reply. A host waits for the next reply of either kind for a fixed time, `rockchip-run` 10 s, so a store may take as long as its storage needs. On the SD card a 6.3 MB image took 3.0 s with two `BUSY` replies; a NOR flash, erasing as it goes, takes about 15 s for 6 MiB.
- **`BOOT`** replies, stops USB as `RUN` does, and boots the slot the boot log names, as at power-up.

A typical update is `HELLO`, `WRITE` (image to staging), `STORE`, `BOOT`; a bench run is `HELLO`, `WRITE`, `RUN`.

## Slots

The image is ab-boot's slot image, built by `ab_boot::slot::build(&LAYOUT, load_address, program, files)`: a header with the entry point and one SHA-256 over all the parts, then the parts. The loader streams it through `ab_boot::slot::SlotWriter` to the card, then `BootLog::try_slot(slot, 3)`.

When the loader boots a slot it loads the parts, checks their digests, starts the watchdog (11.2 s) and jumps with `x0` = `ab_boot::handoff(slot)`: `"SXSL"` as a big-endian `u32` in the top 32 bits, the slot's index in the low byte. A program finds its slot with `ab_boot::from_handoff(x0)` and calls the boot log's `confirm` once it works; nothing on USB confirms a slot. Until it does, each reset (a crash returning to the loader, or the watchdog) uses up a try, and after 3 the loader boots the confirmed slot.

The loader waits 3 s for a command at power-up and whenever a slot's program returns to it; then it boots a slot. Any command in those 3 s keeps it waiting for the host.

## Hand-back

A program booted from a slot is not the loader, so the host has to ask it for the loader. Any program that wants this carries a vendor interface:

- **Interface:** class `0xFF`, subclass 0, protocol 0, no endpoints (interface 3 on the headset).
- **Windows binding:** the device is bcdUSB 2.01 with a BOS descriptor holding a Microsoft OS 2.0 platform capability (vendor code `0x20`). Its descriptor set gives that interface the compatible ID `WINUSB` and the `DeviceInterfaceGUIDs` `{09D6326A-227C-4BF6-9C2D-FCE2484891ED}`, so Windows binds WinUSB by itself. [`src/usb/hand_back.rs`](../src/usb/hand_back.rs) builds both and answers the requests; it has no hardware in it.
- **The request:** bmRequestType `0x41` (vendor, interface, host to device), bRequest `0x01`, wValue 0, wIndex the interface number, no data.

On it the program serves USB for 20 ms more (the request's status stage), stops its device, clears the slot-boot flag, and returns to the loader. With the flag clear the loader does not boot a slot after 3 s: it waits for the host for as long as it takes. The host closes the interface and waits for the loader's port: `rockchip-run` waits up to 15 s, and on Windows the port takes about a second to appear. If it cannot open it at once, it should retry rather than fail.

On the RK3566 coming back to the loader is not a chip reset: core 0 restarts through `RMR_EL3` into a trampoline in the PMU SRAM that jumps to the loader (`loader::exit`). On another chip it may be one, with a flag that survives the reset (an RTC register, say) telling the boot-select to wait for the host. The host can't tell the difference: either way the device goes and the loader's port comes back.

## What is the RK3566's, and what could be shared

Board-specific (sunxi-hal would provide its own):

- The USB device controller and its driver (DWC3 here; MUSB on Allwinner).
- The board ID in `HELLO`'s reply, and what the host derives from it.
- The memory map: the ranges `WRITE` allows, where the loader lives, and `STAGING`.
- How a program gets back to the loader (`loader::exit`: the PMU SRAM trampoline and `RMR_EL3`), and the flag that says "came back from a slot" (a word in the PMU SRAM).
- The watchdog, and what lets its timeout reset the chip.
- The card's layout (`slots::LAYOUT`: idblock to 8 MiB, the log at 8 and 12 MiB, slots at 16 and 48 MiB) and the storage driver under ab-boot.
- How the loader itself is installed (MaskROM, the SD idblock).

Hardware-free, and could move to a shared crate:

- The header, reply, statuses, CRC-32 and command semantics (`src/loader.rs` has them beside the RK3566's remap code), and the host side in `tools/rockchip-run/src/loader.rs`.
- The command loop that parses a stream and acts, given a memory checker and actions for `RUN`, `STORE` and `BOOT`.
- `slots::Ticking`, which wraps ab-boot storage to serve USB and send `BUSY` between its operations.
- The hand-back interface, its MS OS 2.0 descriptors and its request (`src/usb/hand_back.rs`), and the host's request (`tools/rockchip-run/src/hand_back.rs`).
- Slot images, the boot log and trials, already shared through ab-boot.
