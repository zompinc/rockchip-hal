//! Measures the TRNG: for two sample counts, 256 outputs of 256 bits each,
//! with the share of one bits, repeats, the worst bit position's bias and a
//! chi-square over byte values (about 255 for uniform bytes, give or take
//! 23). Ends with `rng: ...`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    mmu,
    rng::Trng,
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// Outputs per sample count.
const OUTPUTS: usize = 256;
/// How many outputs have each bit set, for unbiased bits.
const HALF: i64 = 128;
/// How often each byte value turns up in uniform output: 8 KiB over 256.
const EXPECTED: i64 = 32;
/// The bits in all the outputs.
const TOTAL_BITS: u32 = 256 * 256;

fn main() -> ! {
    timer::init();
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(uart, "\nrockchip-hal {} rng", env!("FIRMWARE_VERSION")).ok();
    for samples in [1000, 100] {
        if measure(&mut uart, samples).is_err() {
            writeln!(uart, "rng: failed: no output with {samples} samples").ok();
            halt();
        }
    }
    writeln!(uart, "rng: done").ok();
    halt()
}

fn measure(uart: &mut Uart2, samples: u32) -> Result<(), rockchip_hal::rng::Timeout> {
    let mut trng = Trng::with_samples(samples);
    let mut outputs = [[0u8; 32]; OUTPUTS];
    let start = timer::now_us();
    for out in &mut outputs {
        *out = trng.generate()?;
    }
    let us = (timer::now_us() - start) / OUTPUTS as u64;

    let mut ones = 0u32;
    let mut per_bit = [0u32; 256];
    let mut bytes = [0u32; 256];
    for out in &outputs {
        for (i, &b) in out.iter().enumerate() {
            ones += b.count_ones();
            bytes[usize::from(b)] += 1;
            for bit in 0..8 {
                per_bit[8 * i + bit] += u32::from(b >> bit & 1);
            }
        }
    }
    let worst = per_bit
        .iter()
        .map(|&c| (i64::from(c) - HALF).abs())
        .max()
        .unwrap_or(0);
    let mut repeats = 0;
    for i in 0..OUTPUTS {
        if outputs[..i].contains(&outputs[i]) {
            repeats += 1;
        }
    }
    // Chi-square of byte counts against 32 each, times 32 to stay integral.
    let chi32: i64 = bytes
        .iter()
        .map(|&c| (i64::from(c) - EXPECTED).pow(2))
        .sum();
    writeln!(
        uart,
        "{samples:5} samples: {us} us per output; ones {}.{:02}%; {repeats} repeats; worst bit {worst} of {HALF} off; chi-square {}",
        ones * 100 / TOTAL_BITS,
        ones * 10_000 / TOTAL_BITS % 100,
        chi32 / EXPECTED
    )
    .ok();
    writeln!(uart, "  first: {:02x?}", outputs[0]).ok();
    writeln!(uart, "  second: {:02x?}", outputs[1]).ok();
    Ok(())
}

fn halt() -> ! {
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    halt()
}
