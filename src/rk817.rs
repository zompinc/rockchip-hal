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

/// `SYS_CFG(3)`: bits 7:6 choose what [`restart`] resets, bit 2 starts it.
const SYS_CFG3: u8 = 0xF4;
const RST_FUNC_MASK: u8 = 0b11 << 6;
/// `RST_FUNC` 0: reset the whole device, its outputs included (1 resets only
/// its registers).
const RST_FUNC_DEV: u8 = 0;
const DEV_RST: u8 = 1 << 2;

/// Restarts the RK817 and with it the SoC: the board leaves USB and comes
/// back in MaskROM about 5 s later. But with USB's 5 V present throughout,
/// that boot ROM then never runs uploaded code (`docs/manual-tests.md`,
/// 2026-12-06), so this is no substitute for unplugging the board. Returns only
/// if the bus fails.
///
/// # Errors
///
/// The bus's.
pub fn restart(i2c: &mut I2c) -> Result<core::convert::Infallible, Error> {
    let cfg = i2c.read_reg(ADDRESS, SYS_CFG3)?;
    i2c.write_reg(
        ADDRESS,
        SYS_CFG3,
        (cfg & !RST_FUNC_MASK) | RST_FUNC_DEV | DEV_RST,
    )?;
    loop {
        core::hint::spin_loop();
    }
}

/// The RTC's registers: time from `SECONDS` (BCD: seconds, minutes, hours,
/// day, month, year, weekday), the alarm from `ALARM_SECONDS` (the same, less
/// the weekday). Linux's `rtc-rk808.c`.
const RTC_SECONDS: u8 = 0x00;
const RTC_ALARM_SECONDS: u8 = 0x07;
const RTC_CTRL: u8 = 0x0D;
const RTC_STATUS: u8 = 0x0E;
const RTC_INT: u8 = 0x0F;
/// `RTC_CTRL`: bit 0 stops the clock, bit 7 reads the latched time.
const RTC_STOP: u8 = 1 << 0;
const RTC_READSEL: u8 = 1 << 7;
/// `RTC_INT`: bit 3 enables the alarm.
const RTC_IT_ALARM: u8 = 1 << 3;
/// Writing it clears every `RTC_STATUS` flag.
const RTC_STATUS_ALL: u8 = 0xFE;
/// `SYS_CFG(3)` bit 0: power off.
const DEV_OFF: u8 = 1 << 0;

/// Powers the board off and has the RK817's RTC alarm power it back on
/// `seconds` (1-59) later: a full power-up of the power chip and the SoC,
/// with only USB's 5 V left on. Works, but as with [`restart`], the boot ROM
/// that comes up never runs uploaded code. Sets the RTC to midnight,
/// 1 January 2026. Returns only if the bus fails.
///
/// # Errors
///
/// The bus's.
///
/// # Panics
///
/// If `seconds` is not 1-59.
pub fn power_cycle(i2c: &mut I2c, seconds: u8) -> Result<core::convert::Infallible, Error> {
    assert!((1..60).contains(&seconds), "alarm must be 1-59 s away");
    let bcd = |v: u8| ((v / 10) << 4) | (v % 10);
    // 2026-01-01 00:00:00, a Thursday (weekday 4).
    let midnight = [0x00, 0x00, 0x00, 0x01, 0x01, 0x26, 0x04];
    let alarm = [bcd(seconds), 0x00, 0x00, 0x01, 0x01, 0x26];

    i2c.write_reg(ADDRESS, RTC_INT, 0)?;
    i2c.write_reg(ADDRESS, RTC_CTRL, RTC_READSEL | RTC_STOP)?;
    for (reg, value) in (RTC_SECONDS..).zip(midnight) {
        i2c.write_reg(ADDRESS, reg, value)?;
    }
    for (reg, value) in (RTC_ALARM_SECONDS..).zip(alarm) {
        i2c.write_reg(ADDRESS, reg, value)?;
    }
    i2c.write_reg(ADDRESS, RTC_STATUS, RTC_STATUS_ALL)?;
    i2c.write_reg(ADDRESS, RTC_CTRL, RTC_READSEL)?;
    i2c.write_reg(ADDRESS, RTC_INT, RTC_IT_ALARM)?;
    let cfg = i2c.read_reg(ADDRESS, SYS_CFG3)?;
    i2c.write_reg(ADDRESS, SYS_CFG3, cfg | DEV_OFF)?;
    loop {
        core::hint::spin_loop();
    }
}
