//! The clock and reset unit (CRU): the console's clock and the whole-chip reset.

use crate::mmio;

/// Base address of the CRU.
pub const BASE: usize = 0xFDD2_0000;

/// `CRU_GLB_SRST_FST`: writing [`GLB_SRST_FST_VALUE`] resets the whole chip.
const GLB_SRST_FST: usize = BASE + 0xD4;
/// The key that makes a write to `GLB_SRST_FST` reset the chip, as Linux's
/// Rockchip clock driver uses on restart.
const GLB_SRST_FST_VALUE: u32 = 0xFDB9;

/// `CRU_CLKSEL_CON54`: bits 13:12 pick UART2's clock, 2 being the 24 MHz
/// oscillator. The reset value, 0, is a divided GPLL. Register and fields
/// from Linux's `clk-rk3568.c`.
const CLKSEL_CON54: usize = BASE + 0x100 + 54 * 4;
const UART2_SEL_MASK: u16 = 0b11 << 12;
const UART2_SEL_XIN24M: u16 = 2 << 12;
/// `CRU_CLKGATE_CON28`: a set bit stops the clock. Bit 0 gates UART2's bus
/// clock (`pclk_uart2`), bit 3 its baud clock (`sclk_uart2`).
const CLKGATE_CON28: usize = BASE + 0x300 + 28 * 4;
const UART2_GATES: u16 = 1 << 0 | 1 << 3;

/// Runs UART2 from the 24 MHz oscillator, with its clocks on, whatever the
/// boot ROM left.
pub fn uart2_clock_24m() {
    mmio::write_masked(CLKGATE_CON28, UART2_GATES, 0);
    mmio::write_masked(CLKSEL_CON54, UART2_SEL_MASK, UART2_SEL_XIN24M);
}

/// Resets the whole chip. The boot ROM then starts again; with no SD card
/// (and no eMMC on the ZERO 3W) it finds nothing to boot and enters MaskROM
/// mode, where `rockchip-run` can load the next program.
pub fn reset() -> ! {
    mmio::write(GLB_SRST_FST, GLB_SRST_FST_VALUE);
    loop {
        core::hint::spin_loop();
    }
}
