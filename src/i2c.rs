//! Rockchip's I2C controllers (Linux's `rk3x`), polled, as the bus master.
//!
//! I2C0, the RK817 power chip's bus on the ZERO 3W, and I2C3, its USB-C
//! controller's. Register map
//! and the order of operations from Linux's `i2c-rk3x.c`.

use crate::{cru, grf, mmio, timer};

/// Base address of I2C0.
pub const I2C0_BASE: usize = 0xFDD4_0000;
/// Base address of I2C3.
pub const I2C3_BASE: usize = 0xFE5C_0000;

const CON: usize = 0x00;
const CLKDIV: usize = 0x04;
const MRXADDR: usize = 0x08;
const MRXRADDR: usize = 0x0C;
const MTXCNT: usize = 0x10;
const MRXCNT: usize = 0x14;
const IEN: usize = 0x18;
const IPD: usize = 0x1C;
const TXDATA0: usize = 0x100;
const RXDATA0: usize = 0x200;

const CON_EN: u32 = 1 << 0;
/// `CON` bits 2:1: the transfer mode.
const MOD_TX: u32 = 0 << 1;
/// Sends the address and register from `MRXADDR`/`MRXRADDR`, then reads.
const MOD_REGISTER_TX: u32 = 1 << 1;
const CON_START: u32 = 1 << 3;
const CON_STOP: u32 = 1 << 4;
/// NACK the last byte read, as a read must end.
const CON_LASTACK: u32 = 1 << 5;
/// Stop at a NACK.
const CON_ACTACK: u32 = 1 << 6;

const INT_MBTF: u32 = 1 << 2;
const INT_MBRF: u32 = 1 << 3;
const INT_START: u32 = 1 << 4;
const INT_STOP: u32 = 1 << 5;
const INT_NAKRCV: u32 = 1 << 6;
const INT_ALL: u32 = 0x7F;

/// `MRXADDR`/`MRXRADDR`: byte 0 holds a valid address.
const ADDR_VALID: u32 = 1 << 24;

/// SCL low and high: 8 x (16 + 1) and 8 x (14 + 1) controller clocks, about
/// 100 kHz from 25 MHz and slower from less ([`cru::i2c0_clock`]).
const CLKDIV_100K: u32 = (14 << 16) | 16;

/// How long a byte may take at the slowest clock this driver may end up with.
const TIMEOUT_US: u64 = 50_000;

/// What can go wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The device did not acknowledge its address or a byte.
    Nack,
    /// The controller did not finish in time.
    Timeout,
}

/// One I2C controller.
pub struct I2c {
    base: usize,
}

impl I2c {
    /// I2C0, with its clock and pins (`GPIO0_B1` SCL, `GPIO0_B2` SDA) set
    /// up. Call [`timer::init`] first: the driver times out with the counter.
    #[must_use]
    pub fn i2c0() -> Self {
        cru::i2c0_clock();
        grf::i2c0();
        Self::new(I2C0_BASE)
    }

    /// I2C3 on its M1 pins (`GPIO3_B5` SCL, `GPIO3_B6` SDA), with its clock
    /// from the 24 MHz crystal: a little under 100 kHz. Call [`timer::init`]
    /// first.
    #[must_use]
    pub fn i2c3() -> Self {
        cru::i2c3_clock();
        grf::i2c3_m1();
        Self::new(I2C3_BASE)
    }

    fn new(base: usize) -> Self {
        let i2c = Self { base };
        i2c.write(CON, 0);
        i2c.write(IEN, 0);
        i2c.write(IPD, INT_ALL);
        i2c.write(CLKDIV, CLKDIV_100K);
        i2c
    }

    /// Reads register `reg` of the device at 7-bit address `addr`.
    ///
    /// # Errors
    ///
    /// [`Error::Nack`] if the device does not answer, [`Error::Timeout`] if
    /// the controller hangs.
    pub fn read_reg(&mut self, addr: u8, reg: u8) -> Result<u8, Error> {
        self.write(MRXADDR, (u32::from(addr & 0x7F) << 1) | 1 | ADDR_VALID);
        self.write(MRXRADDR, u32::from(reg) | ADDR_VALID);
        self.start(MOD_REGISTER_TX)?;
        self.write(CON, self.read(CON) | CON_LASTACK);
        self.write(MRXCNT, 1);
        let result = self.wait(INT_MBRF);
        self.write(IPD, INT_MBRF | INT_START);
        let data = self.read(RXDATA0).to_le_bytes()[0];
        self.stop();
        result.map(|()| data)
    }

    /// Writes `value` to register `reg` of the device at 7-bit address
    /// `addr`.
    ///
    /// # Errors
    ///
    /// As [`I2c::read_reg`].
    pub fn write_reg(&mut self, addr: u8, reg: u8, value: u8) -> Result<(), Error> {
        // A read leaves its address marked valid, and a START in TX mode
        // with it so is sometimes never sent: the next wait times out.
        self.write(MRXADDR, 0);
        self.write(MRXRADDR, 0);
        self.start(MOD_TX)?;
        self.write(
            TXDATA0,
            u32::from_le_bytes([(addr & 0x7F) << 1, reg, value, 0]),
        );
        self.write(MTXCNT, 3);
        let result = self.wait(INT_MBTF);
        self.write(IPD, INT_MBTF);
        self.stop();
        result
    }

    /// Sends START in `mode`, stopping at a NACK.
    fn start(&mut self, mode: u32) -> Result<(), Error> {
        self.write(IPD, INT_ALL);
        self.write(CON, CON_EN | mode | CON_START | CON_ACTACK);
        let result = self.wait(INT_START);
        self.write(IPD, INT_START);
        self.write(CON, self.read(CON) & !CON_START);
        if result.is_err() {
            self.stop();
        }
        result
    }

    /// Sends STOP and disables the controller.
    fn stop(&mut self) {
        self.write(CON, self.read(CON) | CON_STOP);
        self.wait(INT_STOP).ok();
        self.write(IPD, INT_ALL);
        self.write(CON, 0);
    }

    /// Waits for interrupt flag `flag`, failing at a NACK.
    fn wait(&self, flag: u32) -> Result<(), Error> {
        let end = timer::now_us() + TIMEOUT_US;
        loop {
            let ipd = self.read(IPD);
            if ipd & INT_NAKRCV != 0 {
                self.write(IPD, INT_NAKRCV);
                return Err(Error::Nack);
            }
            if ipd & flag != 0 {
                return Ok(());
            }
            if timer::now_us() > end {
                return Err(Error::Timeout);
            }
        }
    }

    fn read(&self, reg: usize) -> u32 {
        mmio::read(self.base + reg)
    }

    fn write(&self, reg: usize, value: u32) {
        mmio::write(self.base + reg, value);
    }
}
