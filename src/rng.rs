//! The true random number generator (TRNG): ring oscillators sampled into
//! 256 bits at a time. Registers and sequence from Linux's `rockchip-rng`
//! (`rockchip,rk3568-rng`).
//!
//! Mainline Linux leaves it disabled on the RK3566, whose output it calls of
//! "unacceptably low quality". Use it only mixed through a hash with other
//! sources, never as keys on its own.

use crate::{cru, mmio, timer};

/// Base address of the TRNG.
const BASE: usize = 0xFE38_8000;
/// `TRNG_RNG_CTL`: start (bit 0), enable (bit 1), ring speed (3:2), output
/// length (5:4), with a write mask in the high half.
const CTL: usize = BASE + 0x400;
/// `TRNG_RNG_SAMPLE_CNT`: oscillator samples per output bit.
const SAMPLE_CNT: usize = BASE + 0x404;
/// `TRNG_RNG_DOUT`: the output, eight words.
const DOUT: usize = BASE + 0x410;

const START: u16 = 1 << 0;
const ENABLE: u16 = 1 << 1;
const LEN_256: u16 = 3 << 4;

/// Linux's choice: slower is better, and this scored about 900 of 1000.
const SAMPLES: u32 = 1000;
/// How long a generation may take.
const TIMEOUT_US: u64 = 10_000;

/// A generation did not finish in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout;

/// The TRNG, enabled.
pub struct Trng(());

impl Trng {
    /// Turns the TRNG's clocks on and enables it for 256-bit outputs at
    /// ring speed 0, as Linux does.
    #[must_use]
    pub fn new() -> Self {
        Self::with_samples(SAMPLES)
    }

    /// As [`new`](Self::new), sampling each bit `samples` times.
    #[must_use]
    pub fn with_samples(samples: u32) -> Self {
        cru::trng_clocks_on();
        mmio::write(SAMPLE_CNT, samples);
        mmio::write_masked(CTL, 0xFFFF, LEN_256 | ENABLE);
        Self(())
    }

    /// One 256-bit output.
    ///
    /// # Errors
    ///
    /// [`Timeout`] if the generator does not finish.
    pub fn generate(&mut self) -> Result<[u8; 32], Timeout> {
        mmio::write_masked(CTL, START, START);
        let end = timer::now_us() + TIMEOUT_US;
        while mmio::read(CTL) & u32::from(START) != 0 {
            if timer::now_us() > end {
                return Err(Timeout);
            }
        }
        let mut out = [0; 32];
        for (i, word) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *word = mmio::read(DOUT + 4 * i).to_le_bytes();
        }
        Ok(out)
    }
}

impl Default for Trng {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Trng {
    /// Disables it, as Linux does on suspend.
    fn drop(&mut self) {
        mmio::write_masked(CTL, 0xFFFF, 0);
    }
}
