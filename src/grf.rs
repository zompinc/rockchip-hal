//! The general register files (GRF and PMU GRF): pin multiplexing so far.
//!
//! Rockchip spreads pin functions over the PMU GRF (GPIO0, in the always-on
//! domain) and the GRF (GPIO1-4). Every register here takes a write mask in
//! its high half.

use crate::mmio;

/// Base address of the GRF.
pub const GRF_BASE: usize = 0xFDC6_0000;
/// Base address of the PMU GRF.
pub const PMU_GRF_BASE: usize = 0xFDC2_0000;

/// `GRF_IOFUNC_SEL3`: which of a peripheral's alternative pin sets ("m0",
/// "m1") it uses.
const GRF_IOFUNC_SEL3: usize = GRF_BASE + 0x30C;
/// `PMU_GRF_GPIO0D_IOMUX_L`: functions of `GPIO0_D0` to `D3`, 3 bits each in
/// 4-bit fields.
const PMU_GRF_GPIO0D_IOMUX_L: usize = PMU_GRF_BASE + 0x18;

/// Routes UART2 to its m0 pins: `GPIO0_D1` (TX) and `GPIO0_D0` (RX), pins 8
/// and 10 of the Radxa ZERO 3W's 40-pin header. The same as U-Boot's
/// `board_debug_uart_init` for the RK3568.
pub fn uart2_m0() {
    // Bits 11:10 select UART2's pin set; 0 is m0.
    mmio::write_masked(GRF_IOFUNC_SEL3, 0b11 << 10, 0);
    // Function 1 on both pins: GPIO0_D1 is UART2_TX_M0, GPIO0_D0 UART2_RX_M0.
    mmio::write_masked(PMU_GRF_GPIO0D_IOMUX_L, 0x0077, 0x0011);
}
