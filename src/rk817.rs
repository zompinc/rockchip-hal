//! The RK817 power management chip, at address 0x20 on I2C0 on the ZERO 3W:
//! only what the Wi-Fi module needs so far, its 32 kHz clock. Registers from
//! Linux's `rk808.h` and `clk-rk808.c`.

use crate::i2c::{Error, I2c};

/// The RK817's 7-bit I2C address.
pub const ADDRESS: u8 = 0x20;

/// `CHIP_NAME` and `CHIP_VER`: `0x81`, then `0x7x`.
const ID_MSB: u8 = 0xED;
const ID_LSB: u8 = 0xEE;
/// `SYS_CFG(1)`: bit 7 enables `CLK32KOUT2`, the Wi-Fi module's clock.
const SYS_CFG1: u8 = 0xF2;
const CLK32KOUT2_EN: u8 = 1 << 7;

/// The chip id, `0x817x` for an RK817.
///
/// # Errors
///
/// The bus's.
pub fn chip_id(i2c: &mut I2c) -> Result<u16, Error> {
    let msb = i2c.read_reg(ADDRESS, ID_MSB)?;
    let lsb = i2c.read_reg(ADDRESS, ID_LSB)?;
    Ok(u16::from_be_bytes([msb, lsb]))
}

/// Turns on the 32 kHz clock out of `CLK32KOUT2`. Returns whether it was
/// already on.
///
/// # Errors
///
/// The bus's.
pub fn enable_clkout2(i2c: &mut I2c) -> Result<bool, Error> {
    let cfg = i2c.read_reg(ADDRESS, SYS_CFG1)?;
    if cfg & CLK32KOUT2_EN == 0 {
        i2c.write_reg(ADDRESS, SYS_CFG1, cfg | CLK32KOUT2_EN)?;
    }
    Ok(cfg & CLK32KOUT2_EN != 0)
}
