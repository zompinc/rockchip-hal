//! Milestone 2: runs from DRAM, after Rockchip's DDR init blob. Prints where
//! it runs and what the blob left in `OS_REG2`/`3`, checks the DRAM above its
//! stack, then waits.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    dram, loader, timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// Above the program and its stack (`link-dram.x`).
const CHECK_FROM: usize = 0x0400_0000;
/// One word a MiB.
const CHECK_STEP: usize = 1 << 20;

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} dram-hello: EL{}, running at {:#x}",
        env!("FIRMWARE_VERSION"),
        timer::current_el(),
        main as fn() -> ! as usize,
    )
    .ok();
    writeln!(
        uart,
        "OS_REG2 {:#010x}, OS_REG3 {:#010x}",
        dram::os_reg(2),
        dram::os_reg(3)
    )
    .ok();

    let start = timer::now_us();
    let result = dram::check(CHECK_FROM, CHECK_STEP);
    let ms = (timer::now_us() - start) / 1000;
    match result {
        Ok(words) => writeln!(
            uart,
            "dram: {words} words from {CHECK_FROM:#x} to {:#x} read back in {ms} ms",
            dram::PROGRAM_END
        ),
        Err(addr) => writeln!(uart, "dram: FAILED at {addr:#x}"),
    }
    .ok();

    // Back to the resident loader, if there is one.
    uart.flush();
    loader::exit();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    uart.flush();
    loader::exit();
}
