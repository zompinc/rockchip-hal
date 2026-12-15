//! The SD card slot (SDMMC0) through [`rockchip_hal::sd`]: brings the card
//! up, reads its boot header and times reads and writes, blocking and a
//! step at a time.
//!
//! What it writes it restores: the speed test writes back the blocks it just
//! read, and the pattern test saves 8 blocks near the end of the card,
//! writes a pattern there, reads it back, then puts the saved blocks back.
//! A power cut during that test leaves the pattern in those 8 blocks, which
//! nothing on our cards uses.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    loader,
    sd::{Block, Card, Progress},
    sdmmc::Host,
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// Blocks a speed test moves: 1 MiB.
const SPEED_BLOCKS: u64 = 2048;
/// Blocks a transfer moves at once.
const CHUNK: usize = 64;

static mut BUF: [Block; CHUNK] = [[0; 512]; CHUNK];

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} sd: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();
    match run(&mut uart) {
        Ok(()) => writeln!(uart, "sd: done").ok(),
        Err(e) => writeln!(uart, "sd: failed: {e}").ok(),
    };
    uart.flush();
    loader::exit();
}

fn run(uart: &mut Uart2) -> Result<(), rockchip_hal::sd::Error<rockchip_hal::sdmmc::Error>> {
    // SAFETY: the only reference to BUF, in a program with one thread.
    #[allow(unsafe_code)]
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };

    let mut host = Host::sdmmc0();
    host.init()?;
    let start = timer::now_us();
    let mut card = Card::new(host)?;
    writeln!(
        uart,
        "sd: card up in {} ms: {} blocks ({} MiB), high speed {}, clock {} Hz",
        (timer::now_us() - start) / 1000,
        card.blocks(),
        card.blocks() / 2048,
        card.high_speed(),
        card.clock_hz()
    )
    .ok();

    // The boot ROM's header, written by rockchip-run --sd-image.
    card.read(64, &mut buf[..1])?;
    writeln!(
        uart,
        "sd: block 64 starts {:02x?} ({})",
        &buf[0][..4],
        if &buf[0][..4] == b"RKNS" {
            "RKNS, the boot header"
        } else {
            "no boot header"
        }
    )
    .ok();

    // Read speed: the first MiB.
    let start = timer::now_us();
    for at in (0..SPEED_BLOCKS).step_by(CHUNK) {
        card.read(at, buf)?;
    }
    let read_us = timer::now_us() - start;

    // Write speed: 1 MiB near the end, each chunk written back as read.
    let end = card.blocks() - 4096;
    let mut write_us = 0;
    for at in (end..end + SPEED_BLOCKS).step_by(CHUNK) {
        card.read(at, buf)?;
        let start = timer::now_us();
        card.write(at, buf)?;
        write_us += timer::now_us() - start;
    }
    writeln!(
        uart,
        "sd: 1 MiB read in {} ms ({} KB/s), written in {} ms ({} KB/s)",
        read_us / 1000,
        1_048_576_000 / read_us.max(1),
        write_us / 1000,
        1_048_576_000 / write_us.max(1),
    )
    .ok();

    stepwise(uart, &mut card, buf, end)?;

    // Pattern: 8 blocks just before the speed test's, saved and restored.
    let at = end - 8;
    let (saved, test) = buf.split_at_mut(8);
    card.read(at, saved)?;
    for (i, block) in test[..8].iter_mut().enumerate() {
        for (j, byte) in block.iter_mut().enumerate() {
            *byte = (i * 37 + j * 11).to_le_bytes()[0];
        }
    }
    card.write(at, &test[..8])?;
    let (expected, back) = test.split_at_mut(8);
    card.read(at, &mut back[..8])?;
    let same = expected[..8] == back[..8];
    card.write(at, saved)?;
    card.read(at, &mut back[..8])?;
    let restored = saved[..] == back[..8];
    writeln!(
        uart,
        "sd: pattern at block {at} read back {}, restored {}",
        if same { "same" } else { "DIFFERENT" },
        if restored { "ok" } else { "DIFFERENT" }
    )
    .ok();
    if !same || !restored {
        return Err(rockchip_hal::sd::Error::Unsupported(
            "data did not read back",
        ));
    }
    Ok(())
}

/// The 1 MiB at `end` written back again, a step at a time: how long one
/// poll keeps the caller, which is what audio would wait.
fn stepwise(
    uart: &mut Uart2,
    card: &mut Card<Host>,
    buf: &mut [Block; CHUNK],
    end: u64,
) -> Result<(), rockchip_hal::sd::Error<rockchip_hal::sdmmc::Error>> {
    let (mut polls, mut longest, mut write_us) = (0u32, 0u64, 0);
    for at in (end..end + SPEED_BLOCKS).step_by(CHUNK) {
        card.read(at, buf)?;
        let start = timer::now_us();
        card.begin_write(at, CHUNK)?;
        loop {
            let before = timer::now_us();
            let progress = card.poll_write(buf)?;
            longest = longest.max(timer::now_us() - before);
            polls += 1;
            if progress == Progress::Done {
                break;
            }
        }
        write_us += timer::now_us() - start;
    }
    writeln!(
        uart,
        "sd: 1 MiB written a step at a time in {} ms ({} KB/s): {polls} polls, the longest {longest} us",
        write_us / 1000,
        1_048_576_000 / write_us.max(1),
    )
    .ok();
    Ok(())
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    uart.flush();
    loader::exit();
}
