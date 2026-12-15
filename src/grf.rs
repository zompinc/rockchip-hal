//! The general register files (GRF and PMU GRF): pin functions, pulls and
//! I/O voltages.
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

/// `PMU_GRF_GPIO0B_IOMUX_L`: functions of `GPIO0_B0` to `B3`.
const PMU_GRF_GPIO0B_IOMUX_L: usize = PMU_GRF_BASE + 0x08;
/// `PMU_GRF_GPIO0C_IOMUX_L`: functions of `GPIO0_C0` to `C3`.
const PMU_GRF_GPIO0C_IOMUX_L: usize = PMU_GRF_BASE + 0x10;
/// `PMU_GRF_IO_VSEL0` and `VSEL1`: bit n set in the first marks the I/O
/// domain `VCCIO(n)` as 1.8 V, in the second as 3.3 V. From Linux's
/// `rk3568_iodomain_write`.
const PMU_GRF_IO_VSEL0: usize = PMU_GRF_BASE + 0x140;
const PMU_GRF_IO_VSEL1: usize = PMU_GRF_BASE + 0x144;
/// `GRF_GPIO1D_IOMUX_H`: functions of `GPIO1_D4` to `D7`.
const GRF_GPIO1D_IOMUX_H: usize = GRF_BASE + 0x1C;
/// `GRF_GPIO1D_P`: `GPIO1_D`'s pulls, as `GRF_GPIO2A_P`.
const GRF_GPIO1D_P: usize = GRF_BASE + 0x8C;
/// `GRF_GPIO2A_IOMUX_L`, `_H` and `GRF_GPIO2B_IOMUX_L`: GPIO2's functions,
/// four pins a register. Bank n's start at `0x20 * (n - 1)`.
const GRF_GPIO2A_IOMUX_L: usize = GRF_BASE + 0x20;
const GRF_GPIO2A_IOMUX_H: usize = GRF_BASE + 0x24;
const GRF_GPIO2B_IOMUX_L: usize = GRF_BASE + 0x28;
const GRF_GPIO2B_IOMUX_H: usize = GRF_BASE + 0x2C;
/// `GRF_GPIO2A_P` and `GRF_GPIO2B_P`: pulls, 2 bits a pin, 1 being pull-up.
/// Bank n's start at `0x80 + 0x10 * (n - 1)`.
const GRF_GPIO2A_P: usize = GRF_BASE + 0x90;
const GRF_GPIO2B_P: usize = GRF_BASE + 0x94;

/// Routes UART2 to its m0 pins: `GPIO0_D1` (TX) and `GPIO0_D0` (RX), pins 8
/// and 10 of the Radxa ZERO 3W's 40-pin header. The same as U-Boot's
/// `board_debug_uart_init` for the RK3568.
pub fn uart2_m0() {
    // Bits 11:10 select UART2's pin set; 0 is m0.
    mmio::write_masked(GRF_IOFUNC_SEL3, 0b11 << 10, 0);
    // Function 1 on both pins: GPIO0_D1 is UART2_TX_M0, GPIO0_D0 UART2_RX_M0.
    mmio::write_masked(PMU_GRF_GPIO0D_IOMUX_L, 0x0077, 0x0011);
}

/// Sets up the pins of SDMMC0, the SD card slot: `GPIO1_D5` to `D7` and
/// `GPIO2_A0` (data 0-3), `GPIO2_A1` (command) and `GPIO2_A2` (clock),
/// function 1, pulled up, as Linux's `sdmmc0_bus4`, `sdmmc0_cmd` and
/// `sdmmc0_clk`. Their I/O voltage stays as the boot ROM set it.
pub fn sdmmc0() {
    // D5-D7 in bits 14:4 of GPIO1D's high register; A0-A2 bits 10:0 of
    // GPIO2A's low one.
    mmio::write_masked(GRF_GPIO1D_IOMUX_H, 0x7770, 0x1110);
    mmio::write_masked(GRF_GPIO2A_IOMUX_L, 0x0777, 0x0111);
    mmio::write_masked(GRF_GPIO1D_P, 0xFC00, 0x5400);
    mmio::write_masked(GRF_GPIO2A_P, 0x003F, 0x0015);
}

/// Sets up the pins of SDMMC1, the SDIO bus to the Wi-Fi module on the ZERO
/// 3W: `GPIO2_A3` to `A6` (data 0-3), `GPIO2_A7` (command) and `GPIO2_B0`
/// (clock), function 1, pulled up, as Linux's `sdmmc1_bus4`, `sdmmc1_cmd` and
/// `sdmmc1_clk`. Their I/O domain, `VCCIO4`, runs from the board's 1.8 V
/// supply, so this marks it 1.8 V.
pub fn sdmmc1() {
    mmio::write_masked(PMU_GRF_IO_VSEL0, 1 << 4, 1 << 4);
    mmio::write_masked(PMU_GRF_IO_VSEL1, 1 << 4, 0);
    // A3 in bits 14:12 of the low register; A4-A7 the high one; B0 bits 2:0.
    mmio::write_masked(GRF_GPIO2A_IOMUX_L, 0x7000, 0x1000);
    mmio::write_masked(GRF_GPIO2A_IOMUX_H, 0x7777, 0x1111);
    mmio::write_masked(GRF_GPIO2B_IOMUX_L, 0x0007, 0x0001);
    // Pull-ups on A3-A7 (bits 15:6) and B0 (bits 1:0).
    mmio::write_masked(GRF_GPIO2A_P, 0xFFC0, 0x5540);
    mmio::write_masked(GRF_GPIO2B_P, 0x0003, 0x0001);
}

/// Makes `GPIO0_C0` a GPIO: `WL_REG_ON` on the ZERO 3W, the Wi-Fi module's
/// power enable.
pub fn wifi_reg_on() {
    mmio::write_masked(PMU_GRF_GPIO0C_IOMUX_L, 0x0007, 0);
}

/// Makes `GPIO0_C1` a GPIO: `BT_REG_ON` on the ZERO 3W (Linux's
/// `bt_reg_on_h`), the module's Bluetooth enable.
pub fn bt_reg_on() {
    mmio::write_masked(PMU_GRF_GPIO0C_IOMUX_L, 0x0070, 0);
}

/// Routes UART1 to its m0 pins, as Linux's `uart1m0_xfer`, `_ctsn` and
/// `_rtsn`: `GPIO2_B3` (RX) and `B4` (TX), pulled up, and `B6` (CTS) and
/// `B5` (RTS), all function 2. On the ZERO 3W they carry the Wi-Fi module's
/// Bluetooth HCI.
pub fn uart1_m0() {
    // Bit 8 selects UART1's pin set; 0 is m0.
    mmio::write_masked(GRF_IOFUNC_SEL3, 1 << 8, 0);
    // B3 in bits 14:12 of the low register; B4-B6 bits 10:0 of the high one.
    mmio::write_masked(GRF_GPIO2B_IOMUX_L, 0x7000, 0x2000);
    mmio::write_masked(GRF_GPIO2B_IOMUX_H, 0x0777, 0x0222);
    // Pull-ups on B3 (bits 7:6) and B4 (bits 9:8); none on B5 and B6.
    mmio::write_masked(GRF_GPIO2B_P, 0x3FC0, 0x0140);
}

/// `GRF_GPIO3D_IOMUX_L`: functions of `GPIO3_D0` to `D3`.
const GRF_GPIO3D_IOMUX_L: usize = GRF_BASE + 0x58;

/// Makes `GPIO3_D3` a GPIO: on the ZERO 3W it picks the Wi-Fi module's
/// antenna. Radxa's Linux holds it low as `board-antenna` (active low), the
/// on-board antenna; high selects the U.FL socket.
pub fn antenna_select() {
    mmio::write_masked(GRF_GPIO3D_IOMUX_L, 0x7000, 0);
}

/// Switches the Wi-Fi module to the on-board antenna, as Linux does. At
/// its reset level the pin selects the U.FL socket, and with nothing
/// plugged in there the radio hears almost nothing.
pub fn on_board_antenna() {
    antenna_select();
    crate::gpio::Pin::new(3, 27).set_output(false);
}

/// The I/O domain voltage selections, `PMU_GRF_IO_VSEL0` and `VSEL1`: bit n
/// set in the first marks `VCCIO(n)` 1.8 V, in the second 3.3 V. For
/// diagnostics.
#[must_use]
pub fn io_voltage_select() -> (u32, u32) {
    (
        mmio::read(PMU_GRF_IO_VSEL0) & 0xFFFF,
        mmio::read(PMU_GRF_IO_VSEL1) & 0xFFFF,
    )
}

/// Routes I2C0 to `GPIO0_B1` (SCL) and `GPIO0_B2` (SDA), function 1, as
/// Linux's `i2c0_xfer`: the RK817's bus on the ZERO 3W.
pub fn i2c0() {
    mmio::write_masked(PMU_GRF_GPIO0B_IOMUX_L, 0x0770, 0x0110);
}

/// `GRF_GPIO3B_IOMUX_H`: `GPIO3_B4` to `B7`, three bits each.
const GRF_GPIO3B_IOMUX_H: usize = GRF_BASE + 0x4C;
/// `GRF_IOFUNC_SEL1`: bit 0 routes I2C3 to its M1 pins.
const GRF_IOFUNC_SEL1: usize = GRF_BASE + 0x304;

/// Routes I2C3 to its M1 pins, `GPIO3_B5` (SCL) and `GPIO3_B6` (SDA),
/// function 4, as Linux's `i2c3m1_xfer`: the bus of the ZERO 3W's USB-C
/// controller ([`crate::typec`]).
pub fn i2c3_m1() {
    mmio::write_masked(GRF_IOFUNC_SEL1, 1, 1);
    mmio::write_masked(GRF_GPIO3B_IOMUX_H, 0x0770, 0x0440);
}

/// `GRF_SOC_CON2`: bit 4 lets the watchdog's timeout reset the chip. Upstream
/// TF-A's RK3568 port sets it (`rockchip_system_reset_init`); without it
/// the timeout resets nothing (measured, 2026-12-14). A reset of the chip
/// clears it.
const GRF_SOC_CON2: usize = GRF_BASE + 0x508;
const WDT_RESET_ENABLE: u16 = 1 << 4;

/// Lets the watchdog reset the chip.
pub fn wdt_reset_enable() {
    mmio::write_masked(GRF_SOC_CON2, WDT_RESET_ENABLE, WDT_RESET_ENABLE);
}
