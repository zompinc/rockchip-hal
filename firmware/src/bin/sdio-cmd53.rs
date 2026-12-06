//! Checks SDIO data transfers (CMD53) against byte reads (CMD52): reads the
//! Wi-Fi module's common CIS a byte at a time, then with CMD53 in several
//! ways (1-bit and 4-bit bus, 400 kHz and 12 MHz, odd lengths, blocks) and
//! compares each, going on past failures. Then enables function 1, the Wi-Fi
//! function. Reads only, so it changes nothing on the card but the bus
//! width, block size and enabled functions, which a power cycle resets. Ends
//! with `cmd53: N of M passed`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    cru,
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
    let (drive, sample) = cru::sdmmc1_phase_regs();
    writeln!(
        uart,
        "phases at reset: drive {drive:#x}, sample {sample:#x}"
    )
    .ok();
    match run(&mut host, &mut uart) {
        Ok((passed, total)) => writeln!(uart, "cmd53: {passed} of {total} passed").ok(),
        Err((step, e)) => writeln!(uart, "cmd53: stopped at {step}: {e:?}").ok(),
    };
    loop {
        core::hint::spin_loop();
    }
}

/// Runs every check, going on past failed ones. Returns how many passed of
/// how many ran, or the setup step that failed.
fn run(host: &mut Host, uart: &mut Uart2) -> Result<(usize, usize), (&'static str, sdio::Error)> {
    let step = |name| move |e| (name, e);
    host.init().map_err(|e| ("host init", e.into()))?;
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

    let mut tally = (0, 0);
    let mut report = |name: &str, card: &Card<'_>, result: Result<&[u8], sdio::Error>| {
        tally.1 += 1;
        match result {
            Err(e) => writeln!(
                uart,
                "FAIL {name}: {e:?}, RINTSTS {:#010x}",
                card.host().interrupt_status()
            ),
            Ok(got) => {
                if let Some(at) = got.iter().zip(&reference).position(|(a, b)| a != b) {
                    writeln!(
                        uart,
                        "FAIL {name}: byte {at} differs; got {:02x?}",
                        &got[..got.len().min(16)]
                    )
                } else {
                    tally.0 += 1;
                    writeln!(uart, "pass {name}: {} bytes", got.len())
                }
            }
        }
        .ok();
    };

    let mut buf = [0; LEN];
    let r = card.read_bytes(0, cis, true, &mut buf).map(|()| &buf[..]);
    report("1-bit, 400 kHz, reset phases, 64 bytes", &card, r);

    cru::sdmmc1_phases(1, 0);
    let mut buf = [0; LEN];
    let r = card.read_bytes(0, cis, true, &mut buf).map(|()| &buf[..]);
    report("1-bit, 400 kHz, drive 90, 64 bytes", &card, r);

    let mut buf = [0; 4];
    let r = card.read_bytes(0, cis, true, &mut buf).map(|()| &buf[..]);
    report("1-bit, 400 kHz, drive 90, 4 bytes", &card, r);

    card.use_4bit_bus().map_err(step("4-bit bus"))?;
    let mut buf = [0; LEN];
    let r = card.read_bytes(0, cis, true, &mut buf).map(|()| &buf[..]);
    report("4-bit, 400 kHz, 64 bytes", &card, r);

    card.set_clock(25_000_000).map_err(step("clock"))?;
    let mut buf = [0; LEN];
    let r = card.read_bytes(0, cis, true, &mut buf).map(|()| &buf[..]);
    report("4-bit, 12 MHz, 64 bytes", &card, r);

    let mut odd = [0; 13];
    let r = card.read_bytes(0, cis, true, &mut odd).map(|()| &odd[..]);
    report("4-bit, 12 MHz, 13 bytes", &card, r);

    card.set_block_size(0, 32).map_err(step("block size"))?;
    let mut buf = [0; LEN];
    let r = card.read_blocks(0, cis, true, &mut buf).map(|()| &buf[..]);
    report("4-bit, 12 MHz, 2 blocks of 32", &card, r);

    card.enable_function(1).map_err(step("enable function 1"))?;
    writeln!(uart, "function 1 enabled and ready").ok();
    Ok(tally)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    loop {
        core::hint::spin_loop();
    }
}
