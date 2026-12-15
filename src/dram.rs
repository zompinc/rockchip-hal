//! DRAM, as Rockchip's DDR init blob leaves it before a `dram-*` program
//! runs (see `link-dram.x`).

use crate::{grf::PMU_GRF_BASE, mmio};

/// Where DRAM starts.
pub const BASE: usize = 0;
/// The DRAM on the 1 GB Radxa ZERO 3W.
pub const SIZE: usize = 1 << 30;
/// 2 MiB that [`crate::mmu::enable`] maps uncached, for memory a DMA master
/// walks without cache maintenance (the USB host's rings): just below the
/// resident loader ([`crate::loader::BASE`]).
pub const UNCACHED: usize = crate::loader::BASE - UNCACHED_SIZE;
/// Its size: one 2 MiB block.
pub const UNCACHED_SIZE: usize = 1 << 21;
/// The end of the DRAM programs may use for themselves: [`UNCACHED`] and the
/// loader are above.
pub const PROGRAM_END: usize = UNCACHED;

/// The DDR firewall's region 0: its top and base, in 128 KiB blocks.
const FIREWALL_DDR_RGN0: usize = 0xfe20_0000;
/// Region 0 as the one block at 64 MiB, just above the programs' stack
/// (`link-dram.x`), which nothing uses: top and base both block 512.
const RGN0_UNUSED_BLOCK: u32 = (512 << 16) | 512;

/// Lets non-secure DMA masters (the USB controllers) at DRAM. The boot ROM
/// leaves the DDR firewall's region 0 over all of DRAM, as secure, and a
/// non-secure master gets bus errors on its first DMA: the host controller
/// always, the OTG controller when booted from an SD card (in MaskROM mode
/// the boot ROM makes it secure). TF-A's `sgrf_init` shrinks the region to
/// the first 1 MiB before Linux runs, but a program's own buffers are
/// there; this shrinks it to one unused block. It stays so until the chip
/// resets.
pub fn open_firewall() {
    mmio::write(FIREWALL_DDR_RGN0, RGN0_UNUSED_BLOCK);
}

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
