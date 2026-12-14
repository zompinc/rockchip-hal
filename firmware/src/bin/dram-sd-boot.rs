//! Writes the boot ROM's idblock (the DDR blob and the resident loader) to
//! the SD card in the slot, from DRAM: `rockchip-run <loader> --sd-boot`
//! puts it at [`slots::STAGING`] as a file (a 32-bit length, then the
//! bytes) and runs this. It updates the loader on a card in the board, with
//! no card reader. When the card checks out it resets the chip, and the
//! boot ROM starts the new loader from the card.
//!
//! The boot ROM checks the idblock's SHA-256 hashes, so a write cut short
//! leaves a card that does not boot: the board then starts in MaskROM mode,
//! and `rockchip-run --sd-image` with a card reader puts it right.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    cru, loader,
    sd::{BLOCK_SIZE, Block},
    slots::{self, IDBLOCK, STAGING},
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// Blocks written at once.
const CHUNK: usize = 64;

static mut BUF: [Block; CHUNK] = [[0; BLOCK_SIZE]; CHUNK];
static mut BACK: [Block; CHUNK] = [[0; BLOCK_SIZE]; CHUNK];

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} sd-boot: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();
    match write(&mut uart) {
        Ok(blocks) => {
            writeln!(
                uart,
                "sd-boot: done, {blocks} blocks from block {}; restarting from the card",
                IDBLOCK.start
            )
            .ok();
            uart.flush();
            cru::reset();
        }
        Err(e) => writeln!(uart, "sd-boot: failed: {e}").ok(),
    };
    uart.flush();
    loader::exit();
}

fn write(uart: &mut Uart2) -> Result<usize, &'static str> {
    // SAFETY: `rockchip-run` wrote the file at STAGING, DRAM this program
    // does not otherwise use; BUF and BACK have no other references.
    #[allow(unsafe_code)]
    let (image, buf, back) = unsafe {
        let len = core::ptr::read_volatile(STAGING as usize as *const u32) as usize;
        (
            core::slice::from_raw_parts((STAGING as usize + 4) as *const u8, len),
            &mut *core::ptr::addr_of_mut!(BUF),
            &mut *core::ptr::addr_of_mut!(BACK),
        )
    };
    let blocks = image.len() / BLOCK_SIZE;
    if image.is_empty() || !image.len().is_multiple_of(BLOCK_SIZE) {
        return Err("the file is not whole blocks");
    }
    if !image.starts_with(b"RKNS") {
        return Err("the file is not an idblock (no RKNS)");
    }
    if IDBLOCK.start as usize + blocks > IDBLOCK.end as usize {
        return Err("the idblock would reach the boot log");
    }
    let mut card = slots::card().map_err(|e| {
        writeln!(uart, "sd-boot: {e}").ok();
        "no card"
    })?;
    let start = timer::now_us();
    let mut at = u64::from(IDBLOCK.start);
    for piece in image.chunks(CHUNK * BLOCK_SIZE) {
        let n = piece.len() / BLOCK_SIZE;
        for (block, bytes) in buf.iter_mut().zip(piece.chunks(BLOCK_SIZE)) {
            block.copy_from_slice(bytes);
        }
        card.write(at, &buf[..n]).map_err(|_| "a write failed")?;
        card.read(at, &mut back[..n]).map_err(|_| "a read failed")?;
        if buf[..n] != back[..n] {
            return Err("a block read back different");
        }
        at += n as u64;
    }
    writeln!(
        uart,
        "sd-boot: wrote and read back {blocks} blocks in {} ms",
        (timer::now_us() - start) / 1000
    )
    .ok();
    Ok(blocks)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    uart.flush();
    loader::exit();
}
