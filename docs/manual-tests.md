# Manual tests

Checks that need a person at the board.

## First bench session: hello over MaskROM

The code rests on these assumptions, none yet seen on the board. Each step says what a failure points at.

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
