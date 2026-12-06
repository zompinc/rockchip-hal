//! The AIC8800D80 Wi-Fi and Bluetooth chip on SDIO: setup of its function 1
//! and the message exchange with its boot ROM (and, later, its firmware).
//!
//! Everything here follows Radxa's Linux driver (GitHub `radxa-pkg/aic8800`,
//! `aic8800_bsp`): the chip takes messages through a write FIFO on function
//! 1 and answers through a read FIFO, each message framed with a 4-byte SDIO
//! header. The boot ROM serves memory reads and writes and starting a
//! program; the firmware download is built from those ([`boot`]).

pub mod boot;

use crate::{
    sdio::{self, Card},
    timer,
};

/// Function 1's registers, in the layout Linux calls V3 (D80 family).
pub mod reg {
    /// Interrupt enable; Linux writes `0x07`.
    pub const INTR_ENABLE: u32 = 0x00;
    /// Bit 0: the chip raised a soft interrupt (cleared by writing it 0);
    /// bit 4: the chip is awake.
    pub const INTR_PENDING: u32 = 0x01;
    /// Free 1536-byte receive buffers in the chip; 0 means wait.
    pub const FLOW_CTRL: u32 = 0x03;
    /// What the chip has for the host: 0 nothing, `0x78` a byte-mode
    /// message of [`BYTEMODE_LEN`] words, `1..=0x70` that many 512-byte
    /// blocks.
    pub const MISC_INT_STATUS: u32 = 0x04;
    /// Length of a byte-mode message, in 32-bit words.
    pub const BYTEMODE_LEN: u32 = 0x05;
    /// Linux writes 1 ("no byte mode") during setup.
    pub const BYTEMODE_ENABLE: u32 = 0x07;
    /// The read FIFO: CMD53 at this fixed address.
    pub const RD_FIFO: u32 = 0x0F;
    /// The write FIFO: CMD53 at this fixed address.
    pub const WR_FIFO: u32 = 0x10;
}

/// Function 1's block size, as Linux sets it.
pub const BLOCK: u16 = 512;

/// The size of one of the chip's receive buffers: a message the host sends
/// must be shorter than this times [`reg::FLOW_CTRL`].
const CHIP_BUFFER: usize = 1536;

/// SDIO header type of a configuration message (command or response).
const TYPE_CFG_CMD_RSP: u8 = 0x11;

/// The task id the host sends from (Linux's `DRV_TASK_ID`).
const DRIVER_TASK: u16 = 100;

/// Message ids and tasks.
pub mod msg {
    /// The boot ROM's (and firmware's) debug task.
    pub const TASK_DBG: u16 = 1;
    /// Read a word: params address; reply address, data.
    pub const DBG_MEM_READ_REQ: u16 = 0x400;
    /// Reply to [`DBG_MEM_READ_REQ`].
    pub const DBG_MEM_READ_CFM: u16 = 0x401;
    /// Write a word: params address, data; reply the same.
    pub const DBG_MEM_WRITE_REQ: u16 = 0x402;
    /// Reply to [`DBG_MEM_WRITE_REQ`].
    pub const DBG_MEM_WRITE_CFM: u16 = 0x403;
    /// Write up to 1 KiB: params address, size, then always 1024 data bytes;
    /// reply a status word.
    pub const DBG_MEM_BLOCK_WRITE_REQ: u16 = 0x40B;
    /// Reply to [`DBG_MEM_BLOCK_WRITE_REQ`].
    pub const DBG_MEM_BLOCK_WRITE_CFM: u16 = 0x40C;
    /// Start a program: params address, boot type; reply a status word.
    pub const DBG_START_APP_REQ: u16 = 0x40D;
    /// Reply to [`DBG_START_APP_REQ`].
    pub const DBG_START_APP_CFM: u16 = 0x40E;
    /// The running firmware's MAC management task.
    pub const TASK_MM: u16 = 0;
    /// Ask the firmware's versions; no params. Only the firmware, not the
    /// boot ROM, answers it.
    pub const MM_VERSION_REQ: u16 = 0x0004;
    /// Reply to [`MM_VERSION_REQ`]: first the LMAC version word.
    pub const MM_VERSION_CFM: u16 = 0x0005;
}

/// How many data bytes one block-write message carries.
pub const BLOCK_WRITE: usize = 1024;

/// [`msg::DBG_START_APP_REQ`]'s boot type that Linux uses.
pub const START_APP_AUTO: u32 = 1;

/// The word whose bits 21:16 hold the chip's revision.
pub const CHIP_REV_ADDR: u32 = 0x4050_0000;

/// How long to wait for a reply (Linux waits 6 s).
const REPLY_TIMEOUT_US: u64 = 6_000_000;

/// How long to wait for a free buffer in the chip.
const FLOW_TIMEOUT_US: u64 = 100_000;

/// The largest message this driver sends or takes, in bytes.
pub const MAX_MESSAGE: usize = 2048;

/// What can go wrong talking to the chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The SDIO layer failed.
    Sdio(sdio::Error),
    /// The chip had no free receive buffer for the message.
    NoBuffer,
    /// No reply came in time.
    Timeout,
    /// The chip offered more than [`MAX_MESSAGE`] bytes, or an unknown
    /// status in [`reg::MISC_INT_STATUS`] (the value).
    Status(u8),
    /// A reply that does not parse.
    Malformed,
    /// A reply other than the one awaited (its id).
    Unexpected(u16),
}

impl From<sdio::Error> for Error {
    fn from(e: sdio::Error) -> Self {
        Self::Sdio(e)
    }
}

/// The chip, on a card already set up by [`Card::init`].
pub struct Aic8800<'h> {
    card: Card<'h>,
    buf: [u8; MAX_MESSAGE],
}

impl<'h> Aic8800<'h> {
    /// Moves the card to the 4-bit bus at 12 MHz (CMD53 fails on 1 bit),
    /// then sets function 1 up as Linux does for the D80: block size 512,
    /// enabled, CCCR vendor register `0xF2` = `0x7F` (meaning unknown),
    /// byte mode off, and interrupts enabled (CCCR `0x04` and function 1's
    /// own), though this driver polls.
    ///
    /// # Errors
    ///
    /// The SDIO layer's.
    pub fn new(mut card: Card<'h>) -> Result<Self, Error> {
        card.use_4bit_bus()?;
        card.set_clock(25_000_000)?;
        card.set_block_size(1, BLOCK)?;
        card.enable_function(1)?;
        card.write_byte(0, 0xF2, 0x7F)?;
        card.write_byte(1, reg::BYTEMODE_ENABLE, 1)?;
        card.write_byte(0, 0x04, 0x07)?;
        card.write_byte(1, reg::INTR_ENABLE, 0x07)?;
        Ok(Self {
            card,
            buf: [0; MAX_MESSAGE],
        })
    }

    /// The card, for direct register access.
    pub fn card(&mut self) -> &mut Card<'h> {
        &mut self.card
    }

    /// Reads the word at `addr` in the chip's memory.
    ///
    /// # Errors
    ///
    /// As [`Aic8800::request`].
    pub fn mem_read(&mut self, addr: u32) -> Result<u32, Error> {
        let reply = self.request(
            msg::DBG_MEM_READ_REQ,
            msg::TASK_DBG,
            &addr.to_le_bytes(),
            msg::DBG_MEM_READ_CFM,
        )?;
        match *reply {
            [a0, a1, a2, a3, d0, d1, d2, d3, ..]
                if u32::from_le_bytes([a0, a1, a2, a3]) == addr =>
            {
                Ok(u32::from_le_bytes([d0, d1, d2, d3]))
            }
            _ => Err(Error::Malformed),
        }
    }

    /// Writes `value` to the word at `addr` in the chip's memory.
    ///
    /// # Errors
    ///
    /// As [`Aic8800::request`].
    pub fn mem_write(&mut self, addr: u32, value: u32) -> Result<(), Error> {
        let mut params = [0; 8];
        params[..4].copy_from_slice(&addr.to_le_bytes());
        params[4..].copy_from_slice(&value.to_le_bytes());
        self.request(
            msg::DBG_MEM_WRITE_REQ,
            msg::TASK_DBG,
            &params,
            msg::DBG_MEM_WRITE_CFM,
        )?;
        Ok(())
    }

    /// Copies `data` into the chip's memory at `addr`, a KiB per message, as
    /// Linux's `rwnx_plat_bin_fw_upload_android` does.
    ///
    /// # Errors
    ///
    /// As [`Aic8800::request`]. The status in each reply is not checked, as
    /// Linux does not check it either.
    pub fn upload(&mut self, addr: u32, data: &[u8]) -> Result<(), Error> {
        let mut params = [0; 8 + BLOCK_WRITE];
        for (chunk, at) in data.chunks(BLOCK_WRITE).zip((addr..).step_by(BLOCK_WRITE)) {
            let size = u32::try_from(chunk.len()).unwrap_or(0);
            params[..4].copy_from_slice(&at.to_le_bytes());
            params[4..8].copy_from_slice(&size.to_le_bytes());
            params[8..8 + chunk.len()].copy_from_slice(chunk);
            params[8 + chunk.len()..].fill(0);
            self.request(
                msg::DBG_MEM_BLOCK_WRITE_REQ,
                msg::TASK_DBG,
                &params,
                msg::DBG_MEM_BLOCK_WRITE_CFM,
            )?;
        }
        Ok(())
    }

    /// Has the boot ROM start the program at `addr` and returns the status
    /// it replies with.
    ///
    /// # Errors
    ///
    /// As [`Aic8800::request`].
    pub fn start_app(&mut self, addr: u32, boot_type: u32) -> Result<u32, Error> {
        let mut params = [0; 8];
        params[..4].copy_from_slice(&addr.to_le_bytes());
        params[4..].copy_from_slice(&boot_type.to_le_bytes());
        let reply = self.request(
            msg::DBG_START_APP_REQ,
            msg::TASK_DBG,
            &params,
            msg::DBG_START_APP_CFM,
        )?;
        word(reply, 0).ok_or(Error::Malformed)
    }

    /// Sends message `id` to task `dest` and waits for the reply `reply_id`,
    /// returning its parameters. Other messages in between are skipped.
    ///
    /// # Errors
    ///
    /// [`Error::NoBuffer`] and the SDIO layer's while sending;
    /// [`Error::Timeout`], [`Error::Status`] and [`Error::Malformed`] while
    /// waiting.
    ///
    /// # Panics
    ///
    /// If `params` does not fit in [`MAX_MESSAGE`].
    pub fn request(
        &mut self,
        id: u16,
        dest: u16,
        params: &[u8],
        reply_id: u16,
    ) -> Result<&[u8], Error> {
        self.send(id, dest, params)?;
        let end = timer::now_us() + REPLY_TIMEOUT_US;
        loop {
            let len = self.receive(end)?;
            if let Some((got, range)) = parse_message(&self.buf[..len]) {
                if got == reply_id {
                    return Ok(&self.buf[range]);
                }
            } else {
                return Err(Error::Malformed);
            }
        }
    }

    fn send(&mut self, id: u16, dest: u16, params: &[u8]) -> Result<(), Error> {
        let len = frame(&mut self.buf, id, dest, params);
        let end = timer::now_us() + FLOW_TIMEOUT_US;
        loop {
            let free = usize::from(self.card.read_byte(1, reg::FLOW_CTRL)?);
            if len < free * CHIP_BUFFER {
                break;
            }
            if timer::now_us() > end {
                return Err(Error::NoBuffer);
            }
            timer::delay_us(200);
        }
        self.card
            .write_blocks(1, reg::WR_FIFO, false, &self.buf[..len])?;
        Ok(())
    }

    /// Waits until `end` for the chip to offer data, reads it into the
    /// buffer and returns its length.
    fn receive(&mut self, end: u64) -> Result<usize, Error> {
        let status = loop {
            let s = self.card.read_byte(1, reg::MISC_INT_STATUS)?;
            if s != 0 {
                break s;
            }
            if timer::now_us() > end {
                return Err(Error::Timeout);
            }
            timer::delay_us(100);
        };
        if status & 0x80 != 0 {
            let pending = self.card.read_byte(1, reg::INTR_PENDING)?;
            self.card.write_byte(1, reg::INTR_PENDING, pending & !1)?;
        }
        match status {
            0x78 => {
                let len = usize::from(self.card.read_byte(1, reg::BYTEMODE_LEN)?) * 4;
                if len == 0 || len > sdio::MAX_BYTES {
                    return Err(Error::Status(status));
                }
                self.card
                    .read_bytes(1, reg::RD_FIFO, false, &mut self.buf[..len])?;
                Ok(len)
            }
            1..=0x70 => {
                let len = usize::from(status) * usize::from(BLOCK);
                if len > MAX_MESSAGE {
                    return Err(Error::Status(status));
                }
                self.card
                    .read_blocks(1, reg::RD_FIFO, false, &mut self.buf[..len])?;
                Ok(len)
            }
            _ => Err(Error::Status(status)),
        }
    }
}

/// Frames message `id` from the driver to task `dest` into `buf` and returns
/// the length to send: the SDIO header (length, type, CRC), a zero word, the
/// message header and `params`, padded as Linux pads it to whole 512-byte
/// blocks.
///
/// # Panics
///
/// If the frame does not fit in `buf`.
#[must_use]
pub fn frame(buf: &mut [u8], id: u16, dest: u16, params: &[u8]) -> usize {
    // Linux's L: the message header and parameters.
    let msg_len = 8 + params.len();
    let total = 8 + msg_len;
    let mut len = total.next_multiple_of(4);
    if !len.is_multiple_of(usize::from(BLOCK)) {
        len = (len + 4).next_multiple_of(usize::from(BLOCK));
    }
    let buf = &mut buf[..len];
    buf.fill(0);
    let [lo, hi, ..] = (msg_len + 4).to_le_bytes();
    buf[0] = lo;
    buf[1] = hi & 0x0F;
    buf[2] = TYPE_CFG_CMD_RSP;
    buf[3] = crc8(&buf[..3]);
    let param_len = u16::try_from(params.len()).expect("parameters too long");
    for (i, half) in [id, dest, DRIVER_TASK, param_len].into_iter().enumerate() {
        buf[8 + 2 * i..10 + 2 * i].copy_from_slice(&half.to_le_bytes());
    }
    buf[16..total].copy_from_slice(params);
    len
}

/// Parses the first message in `data`, as the chip sends it: SDIO header,
/// then id, destination, source, parameter length, a pattern word and the
/// parameters. Returns the id and where the parameters are.
#[must_use]
pub fn parse_message(data: &[u8]) -> Option<(u16, core::ops::Range<usize>)> {
    let u16_at = |i: usize| Some(u16::from_le_bytes([*data.get(i)?, *data.get(i + 1)?]));
    let kind = *data.get(2)?;
    if kind & 0x7F != TYPE_CFG_CMD_RSP {
        return None;
    }
    let id = u16_at(4)?;
    let start = 16;
    let end = start + usize::from(u16_at(10)?);
    (end <= data.len()).then_some((id, start..end))
}

/// The CRC Linux's driver puts in byte 3 of the SDIO header
/// (`crc8_ponl_107`): polynomial `0x107`, with the data bits fed in
/// after the shift.
#[must_use]
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in data {
        for bit in (0..8).rev() {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
            if byte & (1 << bit) != 0 {
                crc ^= 0x07;
            }
        }
    }
    crc
}

/// The little-endian word at word index `i` of `data`, if it is there.
#[must_use]
pub fn word(data: &[u8], i: usize) -> Option<u32> {
    let b = data.get(4 * i..4 * i + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// The revision in the word at [`CHIP_REV_ADDR`]: 1 is U01, 3 U02, 7 U03.
/// The second value says whether it is an H chip (bits 23:22 both set).
#[must_use]
pub fn revision(word: u32) -> (u8, bool) {
    let [_, _, b, _] = word.to_le_bytes();
    (b & 0x3F, b & 0xC0 == 0xC0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_crc_matches_the_linux_driver() {
        // SDIO header bytes Linux sends for 4, 8, 12, 0 and 1032 parameter
        // bytes, worked out from its crc8_ponl_107.
        for (params, header) in [
            (4, [0x10, 0x00, 0x11, 0xD5]),
            (8, [0x14, 0x00, 0x11, 0x7E]),
            (12, [0x18, 0x00, 0x11, 0x84]),
            (0, [0x0C, 0x00, 0x11, 0x8D]),
            (1032, [0x14, 0x04, 0x11, 0x2A]),
        ] {
            let mut buf = [0xAA; MAX_MESSAGE];
            let len = frame(&mut buf, 0x400, 1, &[0x5A; 1032][..params]);
            assert_eq!(buf[..4], header, "{params} parameter bytes");
            assert_eq!(len % 512, 0);
        }
    }

    #[test]
    fn frames_a_memory_read() {
        let mut buf = [0xAA; MAX_MESSAGE];
        let len = frame(&mut buf, 0x400, 1, &0x4050_0000u32.to_le_bytes());
        assert_eq!(len, 512);
        assert_eq!(
            buf[..20],
            [
                0x10, 0x00, 0x11, 0xD5, 0, 0, 0, 0, 0x00, 0x04, 0x01, 0x00, 100, 0, 4, 0, 0x00,
                0x00, 0x50, 0x40
            ]
        );
        assert!(buf[20..512].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_full_block_write_needs_two_blocks_and_a_tail() {
        let mut buf = [0; MAX_MESSAGE];
        assert_eq!(frame(&mut buf, 0x40B, 1, &[0; 1032]), 1536);
        // Exactly one block already: no tail.
        assert_eq!(frame(&mut buf, 0x400, 1, &[0; 496]), 512);
        assert_eq!(frame(&mut buf, 0x400, 1, &[0; 497]), 1024);
    }

    #[test]
    fn parses_a_memory_read_reply() {
        let mut data = [0u8; 24];
        data[..3].copy_from_slice(&[20, 0, 0x11]);
        data[4..6].copy_from_slice(&0x401u16.to_le_bytes());
        data[10..12].copy_from_slice(&8u16.to_le_bytes());
        data[16..24].copy_from_slice(&[0, 0, 0x50, 0x40, 1, 2, 3, 4]);
        assert_eq!(parse_message(&data), Some((0x401, 16..24)));
        assert_eq!(parse_message(&data[..20]), None);
        data[2] = 0x01;
        assert_eq!(parse_message(&data), None);
    }

    #[test]
    fn decodes_revisions() {
        assert_eq!(revision(0x0003_0000), (3, false));
        assert_eq!(revision(0x00C7_0000), (7, true));
    }
}
