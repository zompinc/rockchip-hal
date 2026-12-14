//! The watchdog: fed, it lets the program run; stopped, it stays quiet;
//! started again and left alone, it resets the chip, and the boot ROM boots
//! the SD card (or comes up in MaskROM without one).

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    loader, timer,
    uart::{CONSOLE_BAUD, Uart2},
    wdt,
};

rockchip_hal::entry!(main);

/// How long each step runs.
const STEP_US: u64 = 3_000_000;

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} dram-wdt: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();

    let ms = wdt::start(1);
    writeln!(uart, "wdt: started, {ms} ms; feeding it for 3 s").ok();
    let until = timer::now_us() + STEP_US;
    while timer::now_us() < until {
        wdt::feed();
        timer::delay_us(100_000);
    }
    writeln!(uart, "wdt: fed; stopping it, then 3 s unfed").ok();
    wdt::stop();
    timer::delay_us(STEP_US);
    writeln!(uart, "wdt: running {}; still here", wdt::running()).ok();

    let ms = wdt::start(1);
    writeln!(uart, "wdt: started again, {ms} ms, unfed: the chip resets").ok();
    uart.flush();
    let start = timer::now_us();
    timer::delay_us(STEP_US);
    writeln!(
        uart,
        "wdt: FAILED: no reset after {} ms",
        (timer::now_us() - start) / 1000
    )
    .ok();
    wdt::stop();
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
