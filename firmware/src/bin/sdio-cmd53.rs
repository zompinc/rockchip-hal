//! Checks SDIO data transfers (CMD53) against byte reads (CMD52): reads the
//! Wi-Fi module's common CIS a byte at a time, then with CMD53 on the 1-bit
//! bus at 400 kHz, on the 4-bit bus at 12 MHz, with an odd length, and in
//! blocks, and compares each. Then enables function 1, the Wi-Fi function.
//! Reads only, so it changes nothing on the card but the bus width, block
//! size and enabled functions, which a power cycle resets. Ends with
//! `cmd53: PASS` or `cmd53: FAIL ...`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    gpio::Pin,
    grf,
    sdio::{self, Card, cccr},
    sdmmc::Host,
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// `WL_REG_ON`, the module's power enable: `GPIO0_C0`, high for on.
const WL_REG_ON: Pin = Pin::new(0, 16);

/// How many CIS bytes each check reads.
const LEN: usize = 64;

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} sdio-cmd53",
        env!("FIRMWARE_VERSION")
    )
    .ok();

    // Power the module off and on (see sdio-id).
    grf::wifi_reg_on();
    WL_REG_ON.set_output(false);
    timer::delay_us(50_000);
    WL_REG_ON.set_output(true);
    timer::delay_us(100_000);

    let mut host = Host::sdmmc1();
    match run(&mut host, &mut uart) {
        Ok(()) => writeln!(uart, "cmd53: PASS").ok(),
        Err(Failure::Sdio(step, e)) => writeln!(uart, "cmd53: FAIL at {step}: {e:?}").ok(),
        Err(Failure::Mismatch(step, at)) => writeln!(
            uart,
            "cmd53: FAIL at {step}: byte {at} differs from CMD52's"
        )
        .ok(),
    };
    loop {
        core::hint::spin_loop();
    }
}

/// Why a check failed.
enum Failure {
    /// The card or host reported an error during the named step.
    Sdio(&'static str, sdio::Error),
    /// The named step read different bytes from CMD52's, first at `at`.
    Mismatch(&'static str, usize),
}

fn run(host: &mut Host, uart: &mut Uart2) -> Result<(), Failure> {
    let step = |name| move |e| Failure::Sdio(name, e);
    host.init()
        .map_err(|e| Failure::Sdio("host init", e.into()))?;
    let mut card = Card::init(host).map_err(step("card init"))?;

    let mut cis = 0;
    for i in 0..3 {
        cis |= u32::from(
            card.read_byte(0, cccr::CIS_POINTER + i)
                .map_err(step("CIS pointer"))?,
        ) << (8 * i);
    }
    let mut reference = [0; LEN];
    for (addr, byte) in (cis..).zip(reference.iter_mut()) {
        *byte = card.read_byte(0, addr).map_err(step("CMD52 reads"))?;
    }
    writeln!(uart, "CIS at {cis:#x}: {:02x?}", &reference[..16]).ok();

    let check = |name: &'static str, got: &[u8], uart: &mut Uart2| {
        if let Some(at) = got.iter().zip(&reference).position(|(a, b)| a != b) {
            return Err(Failure::Mismatch(name, at));
        }
        writeln!(uart, "{name}: {} bytes match", got.len()).ok();
        Ok(())
    };

    let mut buf = [0; LEN];
    card.read_bytes(0, cis, true, &mut buf)
        .map_err(step("1-bit CMD53"))?;
    check("1-bit, 400 kHz, bytes", &buf, uart)?;

    card.use_4bit_bus().map_err(step("4-bit bus"))?;
    card.set_clock(25_000_000).map_err(step("clock"))?;
    let mut buf = [0; LEN];
    card.read_bytes(0, cis, true, &mut buf)
        .map_err(step("4-bit CMD53"))?;
    check("4-bit, 12 MHz, bytes", &buf, uart)?;

    let mut odd = [0; 13];
    card.read_bytes(0, cis, true, &mut odd)
        .map_err(step("odd-length CMD53"))?;
    check("4-bit, 12 MHz, 13 bytes", &odd, uart)?;

    card.set_block_size(0, 32).map_err(step("block size"))?;
    let mut buf = [0; LEN];
    card.read_blocks(0, cis, true, &mut buf)
        .map_err(step("block CMD53"))?;
    check("4-bit, 12 MHz, 2 blocks of 32", &buf, uart)?;

    card.enable_function(1).map_err(step("enable function 1"))?;
    writeln!(uart, "function 1 enabled and ready").ok();
    Ok(())
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    loop {
        core::hint::spin_loop();
    }
}
