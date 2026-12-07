# The resident loader

The boot ROM's USB device hangs whenever the board is reset with USB connected (`docs/bench.md`), so through MaskROM every run but the first after a power-up needs a PC hibernate. The resident loader (`dram-loader`, [`src/loader.rs`](../src/loader.rs)) needs the boot ROM once per power-up: it stays at the top of DRAM, takes each program over USB and runs it, and the program comes back to it when it ends. A run then takes about half a second.

## How it works

- **Install.** With no loader on USB and the boot ROM ready, `rockchip-run` sends the DDR blob, then `dram-linux-boot` with the loader as its payload; `dram-linux-boot` copies it to `0x3F000000` (`link-loader.x`) and jumps to it. This takes 0.6 s.
- **USB.** The loader stops the boot ROM's USB device and runs its own through ferrix's DWC3 driver: a CDC-ACM serial port, `1209:0010` with serial number `rockchip-hal-loader`, which Windows binds to `usbser` with no driver to install. `rockchip-run` finds it by those IDs, and never takes it for the console.
- **Protocol.** Each command is a 24-byte header (magic `RKL1`, command, address, payload length, payload CRC-32), then for a write its payload; each gets a 16-byte reply (magic, status, value). `HELLO` answers the protocol version, `WRITE` puts the payload in DRAM below the loader or in the system SRAM, checked by CRC, and `RUN` replies, stops the loader's USB device, cleans what it wrote and its own memory from the caches, and jumps there with the MMU off, as the boot ROM would.
- **Coming back.** Bits 12:11 of `PMU_SGRF_SOC_CON1` choose what a core starts in after a reset: `00` the boot ROM, `01` the PMU SRAM (from upstream TF-A's RK3568 port, which restarts BL31 this way). The loader writes a trampoline to the start of the PMU SRAM that jumps to its `_start`, and sets `01`. `loader::exit` resets core 0 through `RMR_EL3`; the core starts in the trampoline 17 us later and the loader runs again from the start. Programs call it at their end and in their panic handler; without a loader installed it waits forever, as before.
- **Stopping USB.** Before it jumps, the loader serves the PC until it has the reply to RUN and has closed the port: a request in flight (the close drops DTR, a control request) keeps the DWC3 from halting. Usually that takes 10 ms; twice in 80 runs the PC had not closed the port within the 0.5 s the loader waits, and the controller would not halt. Then `usb::stop_boot_rom_device` soft-resets the device core, which halts it. Before that reset existed, the next start of the loader found the controller still running and gave up, off USB until a hibernate. The loader now also starts itself again, after a second, on any USB error or panic.

## Limits

- **A full chip reset** (`cru::reset`, a watchdog) clears the remap and goes back to the boot ROM, whose USB device then hangs (`warm-reset` with `WARM_RESET_GLOBAL` set). So a program that hangs, or never calls `loader::exit`, still needs a hibernate: `scripts/cycle-run.sh`.
- **Programs keep below `0x3F000000`** (`dram::PROGRAM_END`); `dram::check` stops there. Linux uses all of DRAM, so after `--linux` the loader is gone.
- **The loader must be built** beside the program: `cargo build --release --features usb --bins`. `rockchip-run --no-loader` skips it.
