//! Watches the host port's CC lines through the USB-C controller's own
//! measure block (the ET7301B, a FUSB302 work-alike), to see what a device
//! plugged into the host port does while the board changes its pull
//! resistors. Phases:
//!
//! 1. `rd`: pull-downs (Rd) on, as at power-up, 3 s. A phone attaches as the
//!    source and host.
//! 2. `open`: no pulls, as `typec::source` leaves the lines for its detach,
//!    2 s.
//! 3. `rp-default`, `rp-1a5`, `rp-3a`: pull-ups (Rp) advertising each
//!    current in turn, 4 s each.
//!
//! The first two print the CC1 and CC2 readings whenever they change:
//! `BC_LVL` (the voltage band, 0-3) and `COMP` (above the comparator's
//! threshold). The pull-up phases print the voltage of the pin a device is
//! on, found with the comparator, every 200 ms: with a sink's 5.1 k Rd it is
//! about 0.41 V at the default current, 0.92 V at 1.5 A and 1.68 V at 3 A.
//! It then leaves the controller as at power-up (Rd, default current), so
//! the next `dram-usb-host` takes its cold-start path.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    i2c::{Error, I2c},
    loader, timer,
    typec::ADDRESS,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

// FUSB302 registers and bits (its datasheet).
const DEVICE_ID: u8 = 0x01;
const SWITCHES0: u8 = 0x02;
const MEASURE: u8 = 0x04;
const CONTROL0: u8 = 0x06;
const POWER: u8 = 0x0B;
const STATUS0: u8 = 0x40;

const PU_EN2: u8 = 1 << 7;
const PU_EN1: u8 = 1 << 6;
const MEAS_CC2: u8 = 1 << 3;
const MEAS_CC1: u8 = 1 << 2;
const PDWN2: u8 = 1 << 1;
const PDWN1: u8 = 1 << 0;

/// `Control0` at its power-up value (default USB current), at 1.5 A and
/// at 3 A (`HOST_CUR`, bits 3:2).
const CONTROL0_DEFAULT: u8 = 0x24;
const CONTROL0_1A5: u8 = 0x28;
const CONTROL0_3A: u8 = 0x2C;
/// Bandgap, receivers and current references, measure block.
const POWER_ON: u8 = 0b0111;
/// `Measure`: the comparator's threshold, `MDAC` in 42 mV steps: 1.6 V.
const MDAC_1V6: u8 = 38;

/// `Status0` bits.
const VBUSOK: u8 = 1 << 7;
const COMP: u8 = 1 << 5;
const BC_LVL: u8 = 0b11;

const RD_US: u64 = 3_000_000;
const OPEN_US: u64 = 2_000_000;
const RP_US: u64 = 4_000_000;
const SAMPLE_US: u64 = 200_000;
/// `MDAC`'s step.
const MDAC_MV: u32 = 42;
/// How long a measurement needs after the measured pin changes.
const SETTLE_US: u64 = 500;

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} typec-probe: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el(),
    )
    .ok();
    if let Err(e) = probe(&mut uart) {
        writeln!(uart, "typec-probe: failed: {e:?}").ok();
    }
    uart.flush();
    loader::exit();
}

fn probe(uart: &mut Uart2) -> Result<(), Error> {
    let mut i2c = I2c::i2c3();
    let id = i2c.read_reg(ADDRESS, DEVICE_ID)?;
    writeln!(
        uart,
        "typec-probe: id {id:#04x}, on arrival switches0 {:#04x} control0 {:#04x} power {:#04x} measure {:#04x} status0 {:#04x}",
        i2c.read_reg(ADDRESS, SWITCHES0)?,
        i2c.read_reg(ADDRESS, CONTROL0)?,
        i2c.read_reg(ADDRESS, POWER)?,
        i2c.read_reg(ADDRESS, MEASURE)?,
        i2c.read_reg(ADDRESS, STATUS0)?,
    )
    .ok();
    i2c.write_reg(ADDRESS, POWER, POWER_ON)?;
    i2c.write_reg(ADDRESS, MEASURE, MDAC_1V6)?;

    let start = timer::now_us();
    i2c.write_reg(ADDRESS, CONTROL0, CONTROL0_DEFAULT)?;
    let pin = watch(&mut i2c, uart, start, "rd", PDWN2 | PDWN1, RD_US)?;
    watch(&mut i2c, uart, start, "open", 0, OPEN_US)?;
    for (name, control0) in [
        ("rp-default", CONTROL0_DEFAULT),
        ("rp-1a5", CONTROL0_1A5),
        ("rp-3a", CONTROL0_3A),
    ] {
        i2c.write_reg(ADDRESS, CONTROL0, control0)?;
        let until = timer::now_us() + RP_US;
        while timer::now_us() < until {
            let mv = volts(&mut i2c, PU_EN2 | PU_EN1 | pin)?;
            let ms = (timer::now_us() - start) / 1000;
            writeln!(uart, "[{ms:5} ms] {name}: {mv} mV").ok();
            timer::delay_us(SAMPLE_US);
        }
    }
    i2c.write_reg(ADDRESS, MEASURE, MDAC_1V6)?;

    // As at power-up, for the next run's cold start.
    i2c.write_reg(ADDRESS, SWITCHES0, PDWN2 | PDWN1)?;
    i2c.write_reg(ADDRESS, CONTROL0, CONTROL0_DEFAULT)?;
    writeln!(uart, "typec-probe: done, left with Rd as at power-up").ok();
    Ok(())
}

/// Sets the pulls to `pulls` and prints CC1's and CC2's readings whenever
/// either changes, for `us`. Returns the measure bit of the pin that read
/// highest at the end: the one a device is on.
fn watch(
    i2c: &mut I2c,
    uart: &mut Uart2,
    start: u64,
    name: &str,
    pulls: u8,
    us: u64,
) -> Result<u8, Error> {
    let until = timer::now_us() + us;
    let mut last = None;
    let mut samples = 0u32;
    while timer::now_us() < until {
        let cc1 = measure(i2c, pulls | MEAS_CC1)?;
        let cc2 = measure(i2c, pulls | MEAS_CC2)?;
        samples += 1;
        if last != Some((cc1, cc2)) {
            let ms = (timer::now_us() - start) / 1000;
            writeln!(
                uart,
                "[{ms:5} ms] {name}: cc1 lvl {} comp {}, cc2 lvl {} comp {}, vbus {}",
                cc1 & BC_LVL,
                u8::from(cc1 & COMP != 0),
                cc2 & BC_LVL,
                u8::from(cc2 & COMP != 0),
                u8::from(cc1 & VBUSOK != 0),
            )
            .ok();
            last = Some((cc1, cc2));
        }
    }
    writeln!(uart, "typec-probe: {name}: {samples} samples").ok();
    let (cc1, cc2) = last.unwrap_or((0, 0));
    Ok(if cc2 & BC_LVL > cc1 & BC_LVL {
        MEAS_CC2
    } else {
        MEAS_CC1
    })
}

/// The voltage on the pin `switches` measures, in mV, to within one `MDAC`
/// step: the comparator says whether it is above `(MDAC + 1) * 42 mV`.
fn volts(i2c: &mut I2c, switches: u8) -> Result<u32, Error> {
    i2c.write_reg(ADDRESS, SWITCHES0, switches)?;
    let (mut low, mut high) = (0u8, 64u8);
    while low < high {
        let mid = u8::midpoint(low, high);
        i2c.write_reg(ADDRESS, MEASURE, mid)?;
        timer::delay_us(SETTLE_US);
        if i2c.read_reg(ADDRESS, STATUS0)? & COMP != 0 {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    Ok(u32::from(low) * MDAC_MV)
}

/// `Status0` with `switches` (the pulls and which pin to measure) set.
fn measure(i2c: &mut I2c, switches: u8) -> Result<u8, Error> {
    i2c.write_reg(ADDRESS, SWITCHES0, switches)?;
    timer::delay_us(SETTLE_US);
    i2c.read_reg(ADDRESS, STATUS0)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    uart.flush();
    loader::exit();
}
