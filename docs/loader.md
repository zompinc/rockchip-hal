# The resident loader

The boot ROM's USB device hangs whenever the board is reset with USB connected (`docs/bench.md`), so through MaskROM every run but the first after a power-up needs a PC hibernate. The resident loader (`dram-loader`, [`src/loader.rs`](../src/loader.rs)) needs the boot ROM once per power-up: it stays at the top of DRAM, takes each program over USB and runs it, and the program comes back to it when it ends. A run then takes about half a second.

## How it works

- **Install.** With no loader on USB and the boot ROM ready, `rockchip-run` sends the DDR blob, then `dram-linux-boot` with the loader as its payload; `dram-linux-boot` copies it to `0x3F000000` (`link-loader.x`) and jumps to it. This takes 0.6 s.
- **USB.** The loader stops the boot ROM's USB device and runs its own through ferrix's DWC3 driver: a CDC-ACM serial port, `1209:0010` with serial number `rockchip-hal-loader`, which Windows binds to `usbser` with no driver to install. `rockchip-run` finds it by those IDs and a serial number ending in `-loader`, and never takes it for the console.
- **Protocol**, ab-boot's `ab-boot-loader`, shared with the other HALs ([loader-protocol.md](loader-protocol.md) has the Radxa's values and links the spec). Each command is a 24-byte header (magic `RKL1`, command, address, payload length, payload CRC-32), then for a write its payload; each gets a 16-byte reply (magic, status, value). `HELLO` answers the protocol version, `WRITE` puts the payload in DRAM below the loader or in the system SRAM, checked by CRC, and `RUN` replies, stops the loader's USB device, cleans what it wrote and its own memory from the caches, and jumps there with the MMU off, as the boot ROM would. Version 2 adds `STORE` and `BOOT` (below); version 3 adds the board's ID to `HELLO`'s reply, and `BUSY` replies while `STORE` works.
- **Coming back.** Bits 12:11 of `PMU_SGRF_SOC_CON1` choose what a core starts in after a reset: `00` the boot ROM, `01` the PMU SRAM (from upstream TF-A's RK3568 port, which restarts BL31 this way). The loader writes a trampoline to the start of the PMU SRAM that jumps to its `_start`, and sets `01`. `loader::exit` resets core 0 through `RMR_EL3`; the core starts in the trampoline 17 us later and the loader runs again from the start. Programs call it at their end and in their panic handler; without a loader installed it waits forever, as before.
- **Stopping USB.** Before it jumps, the loader serves the PC until it has the reply to RUN and has closed the port, then stops its device with ferrix's `stop`, which ends every transfer and waits up to 0.5 s for the DWC3 to halt. About 2 runs in 100 it does not halt, even with the port closed: why is not known. Then `usb::stop_boot_rom_device` soft-resets the device core, which halts it; those runs start 0.6 s later. Before that reset existed, the next start of the loader found the controller still running and gave up, off USB until a hibernate. The loader now also starts itself again, after a second, on any USB error or panic.

## Limits

- **A full chip reset** (`cru::reset`, a watchdog) clears the remap and goes back to the boot ROM, whose USB device then hangs (`warm-reset` with `WARM_RESET_GLOBAL` set). So through MaskROM, a program that hangs, or never calls `loader::exit`, still needs a hibernate: `scripts/cycle-run.sh`. Booted from an SD card the reset comes back to the loader on the card.
- **Programs keep below `0x3F000000`** (`dram::PROGRAM_END`); `dram::check` stops there. Linux uses all of DRAM, so after `--linux` the loader is gone.
- **The loader must be built** beside the program: `cargo build --release --features usb --bins`. `rockchip-run --no-loader` skips it.

## From an SD card

`rockchip-run target/.../dram-loader --sd-image FILE` writes a card that boots the loader: the boot ROM loads `dram-linux-boot` at the start of DRAM with the loader behind it, and it copies the loader to its own address and starts it, as when `rockchip-run` installs it over MaskROM. Then no boot ROM is needed at all, and no hibernate: every power-up starts the loader. Booted from SD the boot ROM never starts its USB, so the loader opens the DDR firewall to the USB controller and sets the PHY up itself (`dram::open_firewall`, `usb::set_up_phy`). On 2026-12-14 it came up on USB about 0.1 s after the DDR blob, and `dram-usb-earphones` ran through it.

## Program slots and updates

The card holds two program slots and a boot log ([`src/slots.rs`](../src/slots.rs), through [ab-boot](https://github.com/zompinc/ab-boot)): the idblock up to 8 MiB, the log's two blocks at 8 and 12 MiB, slot A at 16 MiB and slot B at 48 MiB, 32 MiB each. The loader is the boot-select:

- **At power-up,** and when a program it booted from a slot ends, it waits 3 s for a command from the PC. With none, it boots the slot the log names, or the other if that one does not load (an empty slot, or one whose SHA-256 does not match), with `x0` set to ab-boot's handoff value. With neither, it waits for the PC. Any command from the PC within the 3 s keeps it in loader mode.
- **`STORE`** writes the slot image the PC put in DRAM (at `slots::STAGING`) to the slot not confirmed, reads it back against its digest, and sets it to boot next on trial, 3 tries, sending the PC `BUSY` each second as it goes. **`BOOT`** boots now, as at power-up.
- **Confirming.** A program finds its slot with `slots::booted_from` and calls `slots::confirm` once it works. A program that crashes before that returns to the loader, which boots again and uses up a try; after 3 the board goes back to the confirmed slot.
- **The watchdog.** The loader starts the watchdog ([`src/wdt.rs`](../src/wdt.rs)) with an 11.2 s timeout before it boots a slot, and stops it whenever it starts; a program booted from a slot must `wdt::feed` it. One that hangs resets the chip, and the card's loader boots again, using up a try if the slot is on trial. Without TF-A nothing lets the watchdog reset the chip, so `wdt::start` sets what TF-A's RK3568 port does (`GRF_SOC_CON2` bit 4, `CRU_GLB_RST_CON`). `dram-wdt` checks it: on 2026-12-14 the chip reset 1.5 s after the last feed and the board booted its slot again.

From the PC:

- `rockchip-run <program> --slot` builds the slot image from the program, stores it and boots it, then shows the console. A 110 KB program went from the PC to running in 0.2 s on 2026-12-14 (stored in 98 ms).
- `rockchip-run <dram-loader> --sd-boot` updates the loader on the card: it sends `dram-sd-boot` and the idblock, which writes it at block 64, reads it back and resets the chip, so the boot ROM starts the new loader. 412 blocks took 0.4 s; the new loader was up 1.1 s later. A card left unbootable (a power cut during the write) sends the board to MaskROM; `--sd-image` and a card reader put it right.

On 2026-12-14 a PC hibernate powered the board off and on with nothing sending it commands; it booted slot B on its own. The same day a phone's USB port powered it up, and slot B booted the same way under the watchdog.

Both need the loader on USB. With a slot running, `rockchip-run` gets it back through the hand-back interface ([usb-drivers' `usb-hand-back`](https://github.com/zompinc/usb-drivers/tree/master/crates/usb-hand-back)): a program's USB device carries a vendor interface that Windows binds to `WinUSB` by itself (Microsoft OS 2.0 descriptors), and a vendor request to it makes the program stop its device and return to the loader as if the PC had sent it, so the loader waits for the PC. `rockchip-run` sends it whenever the loader is not on USB and the board's device has such an interface; on 2026-12-14 the loader was back in time for the command each time. A program without the interface needs a power-up while `rockchip-run` waits for the port, within the loader's 3 s: replugging the board does it, a hibernate does not (Windows enumerates the board after the slot has booted).

## Updates from the card

- `rockchip-run <program> --update FILE` signs the program's slot image as an update (ab-boot's `update`) with the key in `UPDATE_SIGNING_KEY`; the program names its product and version in the symbols `UPDATE_PRODUCT` and `UPDATE_VERSION`. `--public-key` prints the key's public half.
- A program installs an update it is given, such as a file on the card, through ab-boot's `update` and `slots`: ab-boot checks the header against the program's product name, keys and version, and hashes the payload as it writes the spare slot. The program then sets that slot on trial and returns to the loader, which boots it after its 3 s wait for a PC.

## Locked boards

Anything on USB can run a program through the loader, and a program's hand-back interface brings the loader back while a slot runs. So a board for real use is locked: the `locked` feature (`cargo build --release --features usb,locked --bin dram-loader`) makes a loader that boots its slot at once and never starts USB; a program for such a board ignores the hand-back request. Such a board runs only what is in its slots, and takes new programs only as signed updates. Its loader falls back only to the confirmed slot, never to an unconfirmed one: the spare may hold an update that failed its check (whose header the installing program wipes) or a dev build.

- **Lock:** with a dev program running from a slot, write the locked loader (`rockchip-run <locked dram-loader> --sd-boot`, with `dram-sd-boot` and `dram-linux-boot` beside it), then have it install the locked program as a signed update. The other order fails: the locked program ignores the hand-back request, so `rockchip-run` cannot reach the loader. On 2026-12-19 the locked loader booted its slot 0.1 s after it started, the program installed a locked update and was running 0.5 s later, and `rockchip-run` could no longer reach a loader.
- **Unlock:** write the dev loader to the card's boot area in a card reader: `rockchip-run <dev dram-loader> --sd-image FILE`, then write `FILE` from byte 32768 (block 64) on, leaving block 0 and the partition alone. On 2026-12-20 the board then booted the dev loader, which booted its slot 3 s later with the card's files intact. Powering up with no card (MaskROM), inserting it and `--sd-boot` did not work: `dram-sd-boot` got `SD host: Data` from the hot-inserted card, twice.

The boot ROM's MaskROM mode and the card itself stay open to anyone holding the board: locking guards the USB port, not the hardware.
