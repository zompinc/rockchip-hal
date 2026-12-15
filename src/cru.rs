//! The clock and reset unit (CRU): the clocks this crate's drivers use, and
//! the whole-chip reset.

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
const UART_SEL_MASK: u16 = 0b11 << 12;
const UART_SEL_XIN24M: u16 = 2 << 12;
/// `CRU_CLKGATE_CON28`: a set bit stops the clock. Bit 0 gates UART2's bus
/// clock (`pclk_uart2`), bit 3 its baud clock (`sclk_uart2`).
const CLKGATE_CON28: usize = BASE + 0x300 + 28 * 4;
const UART2_GATES: u16 = 1 << 0 | 1 << 3;

/// Runs UART2 from the 24 MHz oscillator, with its clocks on, whatever the
/// boot ROM left.
pub fn uart2_clock_24m() {
    mmio::write_masked(CLKGATE_CON28, UART2_GATES, 0);
    mmio::write_masked(CLKSEL_CON54, UART_SEL_MASK, UART_SEL_XIN24M);
}

/// `CRU_CLKSEL_CON52`: bits 13:12 pick UART1's clock, 2 being the 24 MHz
/// oscillator, as for UART2.
const CLKSEL_CON52: usize = BASE + 0x100 + 52 * 4;
/// `CRU_CLKGATE_CON27`: bit 12 gates UART1's bus clock (`pclk_uart1`), bit
/// 15 its baud clock (`sclk_uart1`).
const CLKGATE_CON27: usize = BASE + 0x300 + 27 * 4;
const UART1_GATES: u16 = 1 << 12 | 1 << 15;

/// Runs UART1 from the 24 MHz oscillator, with its clocks on.
pub fn uart1_clock_24m() {
    mmio::write_masked(CLKGATE_CON27, UART1_GATES, 0);
    mmio::write_masked(CLKSEL_CON52, UART_SEL_MASK, UART_SEL_XIN24M);
}

/// `CRU_CLKSEL_CON30`: bits 10:8 pick SDMMC0's controller clock
/// (`clk_sdmmc0`), bits 14:12 SDMMC1's, 0 being the 24 MHz oscillator.
const CLKSEL_CON30: usize = BASE + 0x100 + 30 * 4;
/// `CRU_CLKGATE_CON15`: bits 0 and 1 gate SDMMC0's bus clock (`hclk_sdmmc0`)
/// and controller clock, bits 2 and 3 SDMMC1's.
const CLKGATE_CON15: usize = BASE + 0x300 + 15 * 4;

/// Runs SDMMC0 or SDMMC1 (`n`) from the 24 MHz oscillator, with its clocks
/// on. The controller halves its clock, so it works from 12 MHz.
///
/// # Panics
///
/// If `n` is not 0 or 1.
pub fn sdmmc_clock_24m(n: u8) {
    let (gates, sel) = match n {
        0 => (0b11, 0b111 << 8),
        1 => (0b11 << 2, 0b111 << 12),
        _ => panic!("no SDMMC{n} clock here"),
    };
    mmio::write_masked(CLKGATE_CON15, gates, 0);
    mmio::write_masked(CLKSEL_CON30, sel, 0);
}

/// `CRU_SDMMC0_CON0` and `CON1`, then SDMMC1's at `+ 8`: the phase of the
/// card clock at which the controller drives the bus, and at which it
/// samples the card. Bits 2:1 count 90-degree steps; bits 11:3 add a fine
/// delay line (off here).
const SDMMC0_CON0: usize = BASE + 0x580;
const PHASE_MASK: u16 = 0x07FF << 1;

/// Sets SDMMC0's or SDMMC1's (`n`) drive and sample phases, in 90-degree
/// steps (0-3). Linux drives at 90 degrees and samples at 0 at these
/// speeds.
///
/// # Panics
///
/// If `n` is not 0 or 1.
pub fn sdmmc_phases(n: u8, drive: u8, sample: u8) {
    assert!(n <= 1, "no SDMMC{n} phases here");
    let con0 = SDMMC0_CON0 + 8 * usize::from(n);
    mmio::write_masked(con0, PHASE_MASK, u16::from(drive & 0b11) << 1);
    mmio::write_masked(con0 + 4, PHASE_MASK, u16::from(sample & 0b11) << 1);
}

/// The PMU domain's CRU (`PMUCRU`).
pub const PMU_BASE: usize = 0xFDD0_0000;
/// `PMUCRU_CLKSEL_CON3`: bits 6:0 divide `clk_pdpmu` (PPLL, or GPLL) down to
/// I2C0's controller clock, by the field plus one.
const PMU_CLKSEL_CON3: usize = PMU_BASE + 0x100 + 3 * 4;
/// `PMUCRU_CLKGATE_CON1`: bit 0 gates `pclk_i2c0`, bit 1 `clk_i2c0`.
const PMU_CLKGATE_CON1: usize = PMU_BASE + 0x180 + 4;

/// Gives I2C0 its clocks: `clk_pdpmu` divided by 8. The PLL behind it runs at
/// 200 MHz once set up, or 24 MHz bypassed, so I2C0 gets 25 or 3 MHz.
pub fn i2c0_clock() {
    mmio::write_masked(PMU_CLKGATE_CON1, 0b11, 0);
    mmio::write_masked(PMU_CLKSEL_CON3, 0x7F, 8 - 1);
}

/// `CLKSEL_CON71`: bits 9:8 pick `clk_i2c`, shared by I2C1 to I2C5.
const CLKSEL_CON71: usize = BASE + 0x100 + 71 * 4;
/// `clk_i2c` from `xin24m`.
const I2C_SEL_MASK: u16 = 0b11 << 8;
const I2C_SEL_XIN24M: u16 = 2 << 8;
/// `CLKGATE_CON30`: bit 4 gates `pclk_i2c3`, bit 5 `clk_i2c3`.
const CLKGATE_CON30: usize = BASE + 0x300 + 30 * 4;
const I2C3_GATES: u16 = 1 << 4 | 1 << 5;
/// `CLKGATE_CON32`: bit 10 gates `clk_i2c`.
const CLKGATE_CON32: usize = BASE + 0x300 + 32 * 4;
const I2C_GATE: u16 = 1 << 10;

/// `SOFTRST_CON22`: bit 6 resets `pclk_i2c3`'s side, bit 7 `clk_i2c3`'s.
const SOFTRST_CON22: usize = BASE + 0x400 + 22 * 4;
const I2C3_RESETS: u16 = 1 << 6 | 1 << 7;

/// Gives I2C3 its clocks, from the 24 MHz crystal, and takes it out of
/// reset: it reads as out of reset after the boot ROM, yet does not start a
/// transfer until the reset is released. Bits from Linux's `clk-rk3568.c`
/// and `rockchip,rk3568-cru.h`.
pub fn i2c3_clock() {
    mmio::write_masked(SOFTRST_CON22, I2C3_RESETS, 0);
    mmio::write_masked(CLKSEL_CON71, I2C_SEL_MASK, I2C_SEL_XIN24M);
    mmio::write_masked(CLKGATE_CON32, I2C_GATE, 0);
    mmio::write_masked(CLKGATE_CON30, I2C3_GATES, 0);
}

/// `DCTL` of the OTG port's DWC3 controller, the boot ROM's MaskROM device.
/// Clearing `RUN_STOP` (bit 31) drops the pull-up: the host sees the device
/// leave. Offsets from Linux's `dwc3/core.h`.
const USB_OTG_DCTL: usize = 0xFCC0_0000 + 0xC704;
const DCTL_RUN_STOP: u32 = 1 << 31;

/// Disconnects the boot ROM's USB device, so that the host enumerates the
/// boot ROM afresh once the chip comes back.
fn usb_disconnect() {
    mmio::write(USB_OTG_DCTL, mmio::read(USB_OTG_DCTL) & !DCTL_RUN_STOP);
    // Long enough for the host to see the device leave: about 30 ms at the
    // boot ROM's clock, measured. The counter may not be running.
    for _ in 0..20_000_000 {
        core::hint::spin_loop();
    }
}

/// Resets the whole chip. The boot ROM then starts again and, with no SD card
/// (and no eMMC on the ZERO 3W), comes back on USB in MaskROM mode, but with
/// USB powered throughout it never runs code uploaded to it
/// (`docs/manual-tests.md`, 2026-12-06): only unplugging the board, or a
/// PC hibernate cycle, helps.
pub fn reset() -> ! {
    usb_disconnect();
    mmio::write(GLB_SRST_FST, GLB_SRST_FST_VALUE);
    loop {
        core::hint::spin_loop();
    }
}

/// `CRU_CLKGATE_CON8`: bit 8 gates `hclk_secure_flash`, the bus the TRNG
/// hangs on. `CRU_CLKGATE_CON9`: bits 10 and 11 gate the TRNG's bus and core
/// clocks (`hclk_trng_ns`, `clk_trng_ns`). From Linux's `clk-rk3568.c`.
const CLKGATE_CON8: usize = BASE + 0x300 + 8 * 4;
const CLKGATE_CON9: usize = BASE + 0x300 + 9 * 4;

/// Turns on the clocks of the true random number generator.
pub fn trng_clocks_on() {
    mmio::write_masked(CLKGATE_CON8, 1 << 8, 0);
    mmio::write_masked(CLKGATE_CON9, 1 << 10 | 1 << 11, 0);
}

/// `CRU_CLKGATE_CON26`: bit 13 gates the watchdog's bus clock
/// (`pclk_wdt_ns`), bit 14 its counter's (`tclk_wdt_ns`, the 24 MHz
/// oscillator). `CRU_SOFTRST_CON26`: bits 5 and 6 reset the same two sides.
const CLKGATE_CON26: usize = BASE + 0x300 + 26 * 4;
const WDT_GATES: u16 = 1 << 13 | 1 << 14;
const SOFTRST_CON26: usize = BASE + 0x400 + 26 * 4;
const WDT_RESETS: u16 = 1 << 5 | 1 << 6;

/// `CRU_GLB_RST_CON`: bits 0 and 1 make the temperature sensor's and the
/// watchdog's resets the first global reset, and bit 8 is set with them in
/// upstream TF-A's RK3568 port (`0x01030103`), as here.
const GLB_RST_CON: usize = BASE + 0xDC;
const GLB_RST_TF_A: u16 = 0x0103;

/// Routes the watchdog's reset to the first global reset, as TF-A does.
pub fn wdt_reset_routing() {
    mmio::write_masked(GLB_RST_CON, GLB_RST_TF_A, GLB_RST_TF_A);
}

/// Turns on the watchdog's clocks.
pub fn wdt_clocks_on() {
    mmio::write_masked(CLKGATE_CON26, WDT_GATES, 0);
}

/// Whether the watchdog's clocks are on.
#[must_use]
pub fn wdt_clocks_are_on() -> bool {
    mmio::read(CLKGATE_CON26) & u32::from(WDT_GATES) == 0
}

/// Resets the watchdog, which stops it: nothing else does once it runs.
pub fn wdt_reset() {
    mmio::write_masked(SOFTRST_CON26, WDT_RESETS, WDT_RESETS);
    // A few of its bus clock's cycles.
    for _ in 0..100 {
        core::hint::spin_loop();
    }
    mmio::write_masked(SOFTRST_CON26, WDT_RESETS, 0);
}
