//! Powers the board off through the RK817 and has its RTC alarm power it
//! back on 5 s later: a cold boot into MaskROM without unplugging it.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    i2c::I2c,
    rk817, timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    let mut i2c = I2c::i2c0();
    writeln!(
        uart,
        "\nrockchip-hal {} pmic-cycle: off, and on again in 5 s",
        env!("FIRMWARE_VERSION")
    )
    .ok();
    uart.flush();
    let Err(e) = rk817::power_cycle(&mut i2c, 5);
    writeln!(uart, "pmic-cycle: {e:?}").ok();
    loop {
        uart.poll_reset_request();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    loop {
        uart.poll_reset_request();
    }
}
