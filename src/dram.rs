//! DRAM, as Rockchip's DDR init blob leaves it before a `dram-*` program
//! runs (see `link-dram.x`).

use crate::{grf::PMU_GRF_BASE, mmio};

/// Where DRAM starts.
pub const BASE: usize = 0;
/// The DRAM on the 1 GB Radxa ZERO 3W.
pub const SIZE: usize = 1 << 30;
/// The end of the DRAM programs may use: the resident loader is above
/// ([`crate::loader::BASE`]).
pub const PROGRAM_END: usize = crate::loader::BASE;

/// `PMU_GRF_OS_REG0` to `11`: scratch registers that survive a reset. The DDR
/// blob describes the DRAM it found in `OS_REG2` and `OS_REG3`, which U-Boot's
/// `rockchip_sdram_size` decodes.
///
/// # Panics
///
/// If `n` is 12 or more.
#[must_use]
pub fn os_reg(n: usize) -> u32 {
    assert!(n < 12, "no such OS_REG");
    mmio::read(PMU_GRF_BASE + 0x200 + 4 * n)
}

/// Writes a word unique to its address every `step` bytes from `start` to the
/// end of the DRAM programs may use ([`PROGRAM_END`]), then reads them all
/// back. Returns how many words matched, or the first address that did not.
/// Everything from `start` on is lost.
///
/// # Errors
///
/// The first address whose word read back wrong.
///
/// # Panics
///
/// If `start` or `step` is not a multiple of 4, or `start` is outside DRAM.
pub fn check(start: usize, step: usize) -> Result<usize, usize> {
    assert!(
        start.is_multiple_of(4) && step.is_multiple_of(4) && step > 0,
        "unaligned DRAM check"
    );
    assert!(
        (BASE..PROGRAM_END).contains(&start),
        "DRAM check outside DRAM"
    );
    // DRAM ends below 4 GiB, so the address fits in a word.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "DRAM addresses fit in 32 bits"
    )]
    let pattern = |addr: usize| (addr as u32) ^ 0xA5A5_5A5A;
    for addr in (start..PROGRAM_END).step_by(step) {
        mmio::write(addr, pattern(addr));
    }
    let mut good = 0;
    for addr in (start..PROGRAM_END).step_by(step) {
        if mmio::read(addr) != pattern(addr) {
            return Err(addr);
        }
        good += 1;
    }
    Ok(good)
}
