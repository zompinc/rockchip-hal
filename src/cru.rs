//! The clock and reset unit (CRU): only the whole-chip reset so far.

use crate::mmio;

/// Base address of the CRU.
pub const BASE: usize = 0xFDD2_0000;

/// `CRU_GLB_SRST_FST`: writing [`GLB_SRST_FST_VALUE`] resets the whole chip.
const GLB_SRST_FST: usize = BASE + 0xD4;
/// The key that makes a write to `GLB_SRST_FST` reset the chip, as Linux's
/// Rockchip clock driver uses on restart.
const GLB_SRST_FST_VALUE: u32 = 0xFDB9;

/// Resets the whole chip. The boot ROM then starts again; with no SD card
/// (and no eMMC on the ZERO 3W) it finds nothing to boot and enters MaskROM
/// mode, where `rockchip-run` can load the next program.
pub fn reset() -> ! {
    mmio::write(GLB_SRST_FST, GLB_SRST_FST_VALUE);
    loop {
        core::hint::spin_loop();
    }
}
