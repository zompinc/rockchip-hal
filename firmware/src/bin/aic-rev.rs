//! Milestone 4, first step: talks to the AIC8800D80's boot ROM. Sets up
//! function 1 as Linux does, then asks for the word holding the chip's
//! revision with a memory-read message and prints it. Ends with
//! `aic-rev: U0n` (or the failure).

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    aic8800::{self, Aic8800},
    gpio::Pin,
    grf,
    sdio::Card,
    sdmmc::Host,
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// `WL_REG_ON`, the module's power enable: `GPIO0_C0`, high for on.
const WL_REG_ON: Pin = Pin::new(0, 16);

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(uart, "\nrockchip-hal {} aic-rev", env!("FIRMWARE_VERSION")).ok();

    // Power the module off and on (see sdio-id).
    grf::wifi_reg_on();
    WL_REG_ON.set_output(false);
    timer::delay_us(50_000);
    WL_REG_ON.set_output(true);
    timer::delay_us(100_000);

    let mut host = Host::sdmmc1();
    match run(&mut host, &mut uart) {
        Ok(()) => {}
        Err((step, e)) => {
            writeln!(uart, "aic-rev: failed at {step}: {e:?}").ok();
        }
    }
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}

fn run(host: &mut Host, uart: &mut Uart2) -> Result<(), (&'static str, aic8800::Error)> {
    host.init()
        .map_err(|e| ("host init", aic8800::Error::Sdio(e.into())))?;
    let card = Card::init(host).map_err(|e| ("card init", e.into()))?;
    let mut rx = [0; 2048];
    let mut chip = Aic8800::new(card, &mut rx).map_err(|e| ("function 1 setup", e))?;
    let free = chip
        .card()
        .read_byte(1, aic8800::reg::FLOW_CTRL)
        .map_err(|e| ("flow control", e.into()))?;
    writeln!(uart, "function 1 set up; chip has {free} free buffer(s)").ok();
    let word = chip
        .mem_read(aic8800::CHIP_REV_ADDR)
        .map_err(|e| ("revision read", e))?;
    let (rev, h) = aic8800::revision(word);
    let name = match rev {
        1 => "U01",
        3 => "U02",
        7 => "U03",
        _ => "unknown",
    };
    writeln!(
        uart,
        "word {:#010x}: revision {rev} ({name}){}",
        word,
        if h { ", H chip" } else { "" }
    )
    .ok();
    writeln!(uart, "aic-rev: {name}").ok();
    Ok(())
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}
