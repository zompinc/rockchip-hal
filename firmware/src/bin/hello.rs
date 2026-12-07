//! Milestone 1: proves the toolchain, MaskROM loading and the console. Prints
//! on UART2 (header pins 8 and 10, 115,200 8N1) the version, the exception
//! level and the counter's reading on arrival, then ticks once a second.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

fn main() -> ! {
    timer::init();
    let boot_us = timer::now_us();
    let mut uart = Uart2::new(CONSOLE_BAUD);

    // If the boot ROM had already started the counter, this is the time
    // since power-on; otherwise close to zero.
    writeln!(
        uart,
        "\nrockchip-hal {} hello: EL{}, counter at {}.{:03} ms on arrival",
        env!("FIRMWARE_VERSION"),
        timer::current_el(),
        boot_us / 1000,
        boot_us % 1000,
    )
    .ok();

    let mut ticks: u32 = 0;
    let mut next = timer::now_us();
    loop {
        next += 1_000_000;
        while timer::now_us() < next {
            core::hint::spin_loop();
        }
        ticks = ticks.wrapping_add(1);
        writeln!(uart, "tick {ticks}").ok();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}
