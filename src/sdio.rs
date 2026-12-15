//! SDIO cards on a [`Host`]: bringing the card up, its byte registers
//! (CMD52), data transfers (CMD53, in bytes or blocks), the 4-bit bus and
//! enabling functions.
//!
//! Follows the SD Association's SDIO Simplified Specification and Linux's
//! `mmc/core/sdio.c` for the order of commands.

use crate::{
    sdmmc::{Data, Error as HostError, Host, Response},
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
    /// The card does not support what was asked (a 4-bit bus on a
    /// low-speed card).
    Unsupported,
    /// A function did not report ready after being enabled.
    FunctionNotReady,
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
    /// Function 0's block size for CMD53, 2 bytes, least significant first.
    /// Function n's is at the same offset in its FBR, `0x100 * n`.
    pub const FN0_BLOCK_SIZE: u32 = 0x10;
    /// `CAPABILITY` bit 6: a low-speed card, which may lack the 4-bit bus.
    pub const CAP_LSC: u8 = 1 << 6;
    /// `CAPABILITY` bit 7: a low-speed card that has the 4-bit bus.
    pub const CAP_4BLS: u8 = 1 << 7;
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
/// How long a function may take to report ready once enabled.
const FUNCTION_READY_TIMEOUT_US: u64 = 1_000_000;
/// The most bytes one byte-mode CMD53 moves.
pub const MAX_BYTES: usize = 512;
/// The most blocks one block-mode CMD53 moves.
pub const MAX_BLOCKS: usize = 511;

/// An SDIO card that answers on its relative card address.
pub struct Card<'h> {
    host: &'h mut Host,
    ocr: u32,
    rca: u16,
    /// Each function's CMD53 block size, as last set.
    block_sizes: [u16; 8],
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
        Ok(Self {
            host,
            ocr,
            rca,
            block_sizes: [0; 8],
        })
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

    /// The host the card is on.
    #[must_use]
    pub fn host(&self) -> &Host {
        self.host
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

    /// Moves the card and the host to the 4-bit bus. Do this before any
    /// CMD53: on the ZERO 3W's AIC8800D80, CMD53 reads on the 1-bit bus end
    /// in data CRC and end-bit errors, while on 4 bits they work up to 12 MHz
    /// (2026-12-06).
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a low-speed card without 4-bit support,
    /// and the errors of [`Card::read_byte`].
    pub fn use_4bit_bus(&mut self) -> Result<(), Error> {
        let cap = self.read_byte(0, cccr::CAPABILITY)?;
        if cap & cccr::CAP_LSC != 0 && cap & cccr::CAP_4BLS == 0 {
            return Err(Error::Unsupported);
        }
        let bus = self.read_byte(0, cccr::BUS_CONTROL)?;
        self.write_byte(0, cccr::BUS_CONTROL, (bus & !0b11) | 0b10)?;
        self.host.set_bus_width_4(true);
        Ok(())
    }

    /// Sets the card clock to at most `hz`: up to 25 MHz for a card at
    /// default speed.
    ///
    /// # Errors
    ///
    /// The host's.
    pub fn set_clock(&mut self, hz: u32) -> Result<(), Error> {
        self.host.set_clock(hz)?;
        Ok(())
    }

    /// Enables I/O function `function` (1-7) and waits for it to report
    /// ready.
    ///
    /// # Errors
    ///
    /// [`Error::FunctionNotReady`] if it does not within a second, and the
    /// errors of [`Card::read_byte`].
    pub fn enable_function(&mut self, function: u8) -> Result<(), Error> {
        let bit = 1 << (function & 0b111);
        let enabled = self.read_byte(0, cccr::IO_ENABLE)?;
        self.write_byte(0, cccr::IO_ENABLE, enabled | bit)?;
        let end = timer::now_us() + FUNCTION_READY_TIMEOUT_US;
        while self.read_byte(0, cccr::IO_READY)? & bit == 0 {
            if timer::now_us() > end {
                return Err(Error::FunctionNotReady);
            }
            timer::delay_us(1_000);
        }
        Ok(())
    }

    /// Sets function `function`'s block size for block-mode CMD53.
    ///
    /// # Errors
    ///
    /// The errors of [`Card::read_byte`].
    pub fn set_block_size(&mut self, function: u8, size: u16) -> Result<(), Error> {
        let function = function & 0b111;
        let reg = 0x100 * u32::from(function) + cccr::FN0_BLOCK_SIZE;
        let [lo, hi] = size.to_le_bytes();
        self.write_byte(0, reg, lo)?;
        self.write_byte(0, reg + 1, hi)?;
        self.block_sizes[usize::from(function)] = size;
        Ok(())
    }

    /// Reads `buf.len()` (1 to [`MAX_BYTES`]) bytes from function
    /// `function`'s registers at `addr` with one byte-mode CMD53: from
    /// successive addresses if `incrementing`, else all from `addr` (a FIFO).
    ///
    /// # Errors
    ///
    /// The host's errors, or [`Error::Flags`] if the card reports one.
    ///
    /// # Panics
    ///
    /// If `buf` is empty or longer than [`MAX_BYTES`].
    pub fn read_bytes(
        &mut self,
        function: u8,
        addr: u32,
        incrementing: bool,
        buf: &mut [u8],
    ) -> Result<(), Error> {
        let arg = byte_mode_arg(false, function, addr, incrementing, buf.len());
        let size = block(buf.len());
        self.cmd53(arg, Data::Read(buf), size)
    }

    /// Writes `buf` (1 to [`MAX_BYTES`] bytes) to function `function`'s
    /// registers at `addr` with one byte-mode CMD53, as [`Card::read_bytes`].
    ///
    /// # Errors
    ///
    /// As [`Card::read_bytes`].
    ///
    /// # Panics
    ///
    /// As [`Card::read_bytes`].
    pub fn write_bytes(
        &mut self,
        function: u8,
        addr: u32,
        incrementing: bool,
        buf: &[u8],
    ) -> Result<(), Error> {
        let arg = byte_mode_arg(true, function, addr, incrementing, buf.len());
        let size = block(buf.len());
        self.cmd53(arg, Data::Write(buf), size)
    }

    /// Reads whole blocks, of the size [`Card::set_block_size`] set, with one
    /// block-mode CMD53, as [`Card::read_bytes`].
    ///
    /// # Errors
    ///
    /// As [`Card::read_bytes`].
    ///
    /// # Panics
    ///
    /// If no block size is set, or `buf` is not 1 to [`MAX_BLOCKS`] whole
    /// blocks.
    pub fn read_blocks(
        &mut self,
        function: u8,
        addr: u32,
        incrementing: bool,
        buf: &mut [u8],
    ) -> Result<(), Error> {
        let size = self.block_sizes[usize::from(function & 0b111)];
        let arg = block_mode_arg(false, function, addr, incrementing, size, buf.len());
        self.cmd53(arg, Data::Read(buf), size)
    }

    /// Writes whole blocks with one block-mode CMD53, as
    /// [`Card::read_blocks`].
    ///
    /// # Errors
    ///
    /// As [`Card::read_bytes`].
    ///
    /// # Panics
    ///
    /// As [`Card::read_blocks`].
    pub fn write_blocks(
        &mut self,
        function: u8,
        addr: u32,
        incrementing: bool,
        buf: &[u8],
    ) -> Result<(), Error> {
        let size = self.block_sizes[usize::from(function & 0b111)];
        let arg = block_mode_arg(true, function, addr, incrementing, size, buf.len());
        self.cmd53(arg, Data::Write(buf), size)
    }

    fn cmd53(&mut self, arg: u32, data: Data<'_>, block_size: u16) -> Result<(), Error> {
        let r = self
            .host
            .data_command(53, arg, Response::Short, data, block_size)?;
        let [_, flags, ..] = r[0].to_le_bytes();
        if flags & R5_ERRORS != 0 {
            return Err(Error::Flags(flags));
        }
        Ok(())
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

/// A byte-mode transfer's one block: its length, at most [`MAX_BYTES`].
///
/// # Panics
///
/// If `len` is 0 or over [`MAX_BYTES`].
fn block(len: usize) -> u16 {
    assert!(
        (1..=MAX_BYTES).contains(&len),
        "CMD53 byte mode moves 1-512 bytes"
    );
    u16::try_from(len).unwrap_or(0)
}

/// CMD53's argument: bit 31 write, function in 30:28, bit 27 block mode,
/// bit 26 incrementing address, address in 25:9, count in 8:0 (512 bytes
/// as 0).
fn cmd53_arg(
    write: bool,
    function: u8,
    addr: u32,
    blocks: bool,
    incrementing: bool,
    count: u32,
) -> u32 {
    (u32::from(write) << 31)
        | (u32::from(function & 0b111) << 28)
        | (u32::from(blocks) << 27)
        | (u32::from(incrementing) << 26)
        | ((addr & 0x1_FFFF) << 9)
        | (count & 0x1FF)
}

fn byte_mode_arg(write: bool, function: u8, addr: u32, incrementing: bool, len: usize) -> u32 {
    cmd53_arg(
        write,
        function,
        addr,
        false,
        incrementing,
        u32::from(block(len)),
    )
}

/// # Panics
///
/// If `size` is 0 or `len` is not 1 to [`MAX_BLOCKS`] whole blocks of it.
fn block_mode_arg(
    write: bool,
    function: u8,
    addr: u32,
    incrementing: bool,
    size: u16,
    len: usize,
) -> u32 {
    let size = usize::from(size);
    assert!(size > 0, "set the block size first");
    let blocks = len / size;
    assert!(
        len.is_multiple_of(size) && (1..=MAX_BLOCKS).contains(&blocks),
        "CMD53 block mode moves 1-511 whole blocks"
    );
    cmd53_arg(
        write,
        function,
        addr,
        true,
        incrementing,
        u32::try_from(blocks).unwrap_or(0),
    )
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
