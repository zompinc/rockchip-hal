//! SDIO cards on a [`Host`]: bringing the card up and its byte registers
//! (CMD52). Block transfers (CMD53) come with the Wi-Fi driver.
//!
//! Follows the SD Association's SDIO Simplified Specification and Linux's
//! `mmc/core/sdio.c` for the order of commands.

use crate::{
    sdmmc::{Error as HostError, Host, Response},
    timer,
};

/// What can go wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The host controller reported an error.
    Host(HostError),
    /// No SDIO card answered CMD5.
    NoCard,
    /// The card did not finish powering up.
    NotReady,
    /// A CMD52 response carried error flags (the R5 flags byte).
    Flags(u8),
    /// The card's information structure (CIS) has no manufacturer tuple.
    NoManufacturerId,
}

impl From<HostError> for Error {
    fn from(e: HostError) -> Self {
        Self::Host(e)
    }
}

/// The CCCR, function 0's common registers.
pub mod cccr {
    /// CCCR and SDIO revision.
    pub const REVISION: u32 = 0x00;
    /// SD specification revision.
    pub const SD_REVISION: u32 = 0x01;
    /// I/O enable, one bit a function.
    pub const IO_ENABLE: u32 = 0x02;
    /// I/O ready, one bit a function.
    pub const IO_READY: u32 = 0x03;
    /// I/O abort; bit 3 (`RES`) resets the card's I/O.
    pub const IO_ABORT: u32 = 0x06;
    /// Bus width and control.
    pub const BUS_CONTROL: u32 = 0x07;
    /// Card capabilities.
    pub const CAPABILITY: u32 = 0x08;
    /// Pointer to the common CIS, 3 bytes, least significant first.
    pub const CIS_POINTER: u32 = 0x09;
}

/// A tuple code in the CIS: the manufacturer and card ids.
const CISTPL_MANFID: u8 = 0x20;
/// The tuple code that ends the CIS.
const CISTPL_END: u8 = 0xFF;

/// R5 flags that mean the command failed: CRC error, illegal command,
/// general error, bad function number, out of range.
const R5_ERRORS: u8 = 0xCB;

/// How long a card may take to finish powering up after CMD5.
const READY_TIMEOUT_US: u64 = 1_000_000;

/// An SDIO card that answers on its relative card address.
pub struct Card<'h> {
    host: &'h mut Host,
    ocr: u32,
    rca: u16,
}

impl<'h> Card<'h> {
    /// Brings up the freshly powered SDIO card on `host`, whose clock must be
    /// at the 400 kHz identification rate ([`Host::init`]), and selects it.
    ///
    /// # Errors
    ///
    /// [`Error::NoCard`] if nothing answers CMD5, the other [`Error`]s as
    /// they say.
    pub fn init(host: &'h mut Host) -> Result<Self, Error> {
        // The card must be freshly powered (on the ZERO 3W, by `WL_REG_ON`):
        // one already up ignores CMD0 and needs its I/O reset (CCCR
        // `IO_ABORT`) instead.
        host.first_command(0, 0)?;

        // CMD5 with no voltages asks which the card takes (R4: its OCR).
        let ocr = match host.command(5, 0, Response::ShortNoCrc) {
            Ok(r) => r[0],
            Err(HostError::ResponseTimeout) => return Err(Error::NoCard),
            Err(e) => return Err(e.into()),
        };
        // Then CMD5 with them, until the card says it is ready (bit 31).
        let window = ocr & 0x00FF_8000;
        let end = timer::now_us() + READY_TIMEOUT_US;
        let ocr = loop {
            let r = host.command(5, window, Response::ShortNoCrc)?[0];
            if r & (1 << 31) != 0 {
                break r;
            }
            if timer::now_us() > end {
                return Err(Error::NotReady);
            }
            timer::delay_us(10_000);
        };
        // CMD3: the card picks its address (R6, in the upper half).
        let rca = (host.command(3, 0, Response::Short)?[0] >> 16) as u16;
        // CMD7: select it.
        host.command(7, u32::from(rca) << 16, Response::ShortBusy)?;
        Ok(Self { host, ocr, rca })
    }

    /// The OCR from the last CMD5: bit 31 ready, bits 30:28 the number of I/O
    /// functions, bit 27 memory present, bits 23:0 the voltages it takes.
    #[must_use]
    pub fn ocr(&self) -> u32 {
        self.ocr
    }

    /// How many I/O functions the card has, besides function 0.
    #[must_use]
    pub fn functions(&self) -> u8 {
        ((self.ocr >> 28) & 0b111) as u8
    }

    /// The card's relative address.
    #[must_use]
    pub fn rca(&self) -> u16 {
        self.rca
    }

    /// Reads byte `addr` (17 bits) of function `function`'s registers.
    ///
    /// # Errors
    ///
    /// The host's errors, or [`Error::Flags`] if the card reports one.
    pub fn read_byte(&mut self, function: u8, addr: u32) -> Result<u8, Error> {
        self.cmd52(read_arg(function, addr))
    }

    /// Writes `value` to byte `addr` of function `function`'s registers and
    /// returns what the card reads back.
    ///
    /// # Errors
    ///
    /// As [`Card::read_byte`].
    pub fn write_byte(&mut self, function: u8, addr: u32, value: u8) -> Result<u8, Error> {
        self.cmd52(write_arg(function, addr, value) | (1 << 27))
    }

    /// The manufacturer and card ids from the common CIS's `CISTPL_MANFID`
    /// tuple: what Linux matches SDIO drivers on (`0xc8a1`, `0x0082` for the
    /// AIC8800D80).
    ///
    /// # Errors
    ///
    /// [`Error::NoManufacturerId`] if the CIS has no such tuple, and the
    /// errors of [`Card::read_byte`].
    pub fn manufacturer_id(&mut self) -> Result<(u16, u16), Error> {
        let mut ptr = 0;
        for i in 0..3 {
            ptr |= u32::from(self.read_byte(0, cccr::CIS_POINTER + i)?) << (8 * i);
        }
        // A tuple is a code byte, a link byte (the body's length) and the
        // body. Bounded, in case the card's CIS is corrupt.
        for _ in 0..64 {
            let code = self.read_byte(0, ptr)?;
            if code == CISTPL_END {
                break;
            }
            let link = self.read_byte(0, ptr + 1)?;
            if code == CISTPL_MANFID && link >= 4 {
                let mut body = [0; 4];
                for (i, byte) in (0..).zip(body.iter_mut()) {
                    *byte = self.read_byte(0, ptr + 2 + i)?;
                }
                return Ok((
                    u16::from_le_bytes([body[0], body[1]]),
                    u16::from_le_bytes([body[2], body[3]]),
                ));
            }
            ptr += 2 + u32::from(link);
        }
        Err(Error::NoManufacturerId)
    }

    fn cmd52(&mut self, arg: u32) -> Result<u8, Error> {
        // R5: the flags in bits 15:8, the data in 7:0.
        let [data, flags, ..] = self.host.command(52, arg, Response::Short)?[0].to_le_bytes();
        if flags & R5_ERRORS != 0 {
            return Err(Error::Flags(flags));
        }
        Ok(data)
    }
}

/// CMD52's argument to read: function in bits 30:28, address in 25:9.
fn read_arg(function: u8, addr: u32) -> u32 {
    (u32::from(function & 0b111) << 28) | ((addr & 0x1_FFFF) << 9)
}

/// CMD52's argument to write: the read one with bit 31 set and the data in
/// bits 7:0.
fn write_arg(function: u8, addr: u32, value: u8) -> u32 {
    (1 << 31) | read_arg(function, addr) | u32::from(value)
}
