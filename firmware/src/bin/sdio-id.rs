//! Milestone 3: finds the Wi-Fi module on SDMMC1 and prints its SDIO
//! identity: the card's OCR, its common registers and the manufacturer and
//! card ids from its CIS, which are `c8a1:0082` for an AIC8800D80.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    gpio::Pin,
    grf,
    i2c::I2c,
    rk817,
    sdio::{self, Card},
    sdmmc::Host,
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// `WL_REG_ON`, the module's power enable: `GPIO0_C0`, high for on.
const WL_REG_ON: Pin = Pin::new(0, 16);

/// What Linux's `aic8800` driver matches the AIC8800D80 on.
const AIC8800D80: (u16, u16) = (0xC8A1, 0x0082);

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(uart, "\nrockchip-hal {} sdio-id", env!("FIRMWARE_VERSION")).ok();

    // The module's 32 kHz sleep clock comes from the RK817.
    let mut i2c = I2c::i2c0();
    match rk817::chip_id(&mut i2c).and_then(|id| Ok((id, rk817::enable_clkout2(&mut i2c)?))) {
        Ok((id, was_on)) => writeln!(
            uart,
            "rk817: id {id:#06x}, 32 kHz clock {}",
            if was_on { "already on" } else { "turned on" }
        ),
        Err(e) => writeln!(uart, "rk817: {e:?}; going on without its 32 kHz clock"),
    }
    .ok();

    // Power the module off and on, then wait as Linux's mmc-pwrseq-simple
    // does on this board (post-power-on-delay-ms = 100).
    grf::wifi_reg_on();
    WL_REG_ON.set_output(false);
    timer::delay_us(50_000);
    WL_REG_ON.set_output(true);
    timer::delay_us(100_000);

    let mut host = Host::sdmmc1();
    writeln!(
        uart,
        "sdmmc1: version {:#010x}, config {:#010x}",
        host.version(),
        host.hardware_config()
    )
    .ok();
    if let Err(e) = run(&mut host, &mut uart) {
        writeln!(uart, "sdio-id: {e:?}").ok();
        if e == sdio::Error::NoCard {
            writeln!(
                uart,
                "  no answer to CMD5: check WL_REG_ON, the 1.8 V I/O domain, and the \
                 RK817's 32 kHz clock"
            )
            .ok();
        }
    }
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}

fn run(host: &mut Host, uart: &mut Uart2) -> Result<(), sdio::Error> {
    host.init()?;
    let mut card = Card::init(host)?;
    writeln!(
        uart,
        "card: OCR {:#010x}, {} function(s), RCA {:#06x}",
        card.ocr(),
        card.functions(),
        card.rca()
    )
    .ok();
    write!(uart, "CCCR:").ok();
    for addr in 0..0x14 {
        write!(uart, " {:02x}", card.read_byte(0, addr)?).ok();
    }
    writeln!(uart).ok();
    let (vendor, device) = card.manufacturer_id()?;
    let name = if (vendor, device) == AIC8800D80 {
        "AIC8800D80"
    } else {
        "not the expected AIC8800D80"
    };
    writeln!(uart, "SDIO id {vendor:04x}:{device:04x} ({name})").ok();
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
