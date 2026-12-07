//! The AIC8800D80 Wi-Fi and Bluetooth chip on SDIO: setup of its function 1
//! and the message exchange with its boot ROM (and, later, its firmware).
//!
//! Everything here follows Radxa's Linux driver (GitHub `radxa-pkg/aic8800`,
//! `aic8800_bsp`): the chip takes messages through a write FIFO on function
//! 1 and answers through a read FIFO, each message framed with a 4-byte SDIO
//! header. The boot ROM serves memory reads and writes and starting a
//! program; the firmware download is built from those ([`boot`]).

pub mod boot;
pub mod wifi;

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
/// The packet type of a frame for the air (`aicwf_sdio_aggr`).
const TYPE_DATA: u8 = 0x01;
/// The host descriptor before a frame for the air (`struct hostdesc`).
const HOST_DESC: usize = 28;
/// `TXU_CNTRL_MGMT`: the frame is an 802.11 management frame, whole.
const TX_MGMT: u16 = 1 << 3;
/// The voice queue, which Linux uses for management frames.
const QUEUE_VO: u8 = 3;
/// The best-effort queue, for ordinary data.
const QUEUE_BE: u8 = 1;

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

/// The largest message this driver sends, in bytes once framed (Linux's
/// `CMD_BUF_MAX`).
pub const MAX_SEND: usize = 1536;

/// The largest reply parameters [`Aic8800::request`] keeps.
pub const MAX_REPLY: usize = 512;

/// Header before each received data packet's 802.11 frame (Linux's
/// `RX_HWHRD_LEN`).
pub const RX_HEADER: usize = 60;

/// What can go wrong talking to the chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The SDIO layer failed.
    Sdio(sdio::Error),
    /// The chip had no free receive buffer for the message.
    NoBuffer,
    /// No reply came in time.
    Timeout,
    /// The chip offered more than the receive buffer holds, or an unknown
    /// status in [`reg::MISC_INT_STATUS`] (the value).
    Status(u8),
    /// A reply that does not parse.
    Malformed,
}

impl From<sdio::Error> for Error {
    fn from(e: sdio::Error) -> Self {
        Self::Sdio(e)
    }
}

/// The chip, on a card already set up by [`Card::init`].
pub struct Aic8800<'h, 'b> {
    card: Card<'h>,
    tx: [u8; MAX_SEND],
    rx: &'b mut [u8],
    reply: [u8; MAX_REPLY],
    /// Whether to wait for [`reg::FLOW_CTRL`] before a message: the boot
    /// ROM needs it, the firmware's driver does not do it for commands.
    flow_control: bool,
}

impl<'h, 'b> Aic8800<'h, 'b> {
    /// Moves the card to the 4-bit bus at 12 MHz (CMD53 fails on 1 bit),
    /// then sets function 1 up as Linux does for the D80: block size 512,
    /// enabled, CCCR vendor register `0xF2` = `0x7F` (meaning unknown),
    /// byte mode off, and interrupts enabled (CCCR `0x04` and function 1's
    /// own), though this driver polls. What the chip sends is read into
    /// `rx`, which must hold the largest read: 2 KiB is plenty for the boot
    /// ROM, scan results want tens of KiB (up to `0x70` blocks).
    ///
    /// # Errors
    ///
    /// The SDIO layer's.
    pub fn new(mut card: Card<'h>, rx: &'b mut [u8]) -> Result<Self, Error> {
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
            tx: [0; MAX_SEND],
            rx,
            reply: [0; MAX_REPLY],
            flow_control: true,
        })
    }

    /// The card, for direct register access.
    pub fn card(&mut self) -> &mut Card<'h> {
        &mut self.card
    }

    /// Stops waiting for free chip buffers before each message, as Linux's
    /// Wi-Fi driver does once the firmware runs.
    pub fn firmware_started(&mut self) {
        self.flow_control = false;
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
    /// returning its parameters (at most [`MAX_REPLY`] bytes of them).
    /// Other messages in between are dropped.
    ///
    /// # Errors
    ///
    /// [`Error::NoBuffer`] and the SDIO layer's while sending;
    /// [`Error::Timeout`] and [`Error::Status`] while waiting.
    ///
    /// # Panics
    ///
    /// If `params` does not fit in [`MAX_SEND`].
    pub fn request(
        &mut self,
        id: u16,
        dest: u16,
        params: &[u8],
        reply_id: u16,
    ) -> Result<&[u8], Error> {
        self.send(id, dest, params)?;
        let end = timer::now_us() + REPLY_TIMEOUT_US;
        let mut got = None;
        while got.is_none() {
            let reply = &mut self.reply;
            receive(&mut self.card, self.rx, end, |packet| {
                if let Packet::Message(id, params) = packet
                    && got.is_none()
                    && id == reply_id
                {
                    let n = params.len().min(MAX_REPLY);
                    reply[..n].copy_from_slice(&params[..n]);
                    got = Some(n);
                }
            })?;
        }
        Ok(&self.reply[..got.unwrap_or(0)])
    }

    /// Sends message `id` to task `dest` without waiting for a reply.
    ///
    /// # Errors
    ///
    /// [`Error::NoBuffer`] and the SDIO layer's.
    ///
    /// # Panics
    ///
    /// If `params` does not fit in [`MAX_SEND`].
    pub fn send(&mut self, id: u16, dest: u16, params: &[u8]) -> Result<(), Error> {
        let len = frame(&mut self.tx, id, dest, params);
        self.wait_for_room(len)?;
        self.card
            .write_blocks(1, reg::WR_FIFO, false, &self.tx[..len])?;
        Ok(())
    }

    /// Waits until the chip has room for `len` bytes, when it says.
    fn wait_for_room(&mut self, len: usize) -> Result<(), Error> {
        let end = timer::now_us() + FLOW_TIMEOUT_US;
        while self.flow_control {
            let free = usize::from(self.card.read_byte(1, reg::FLOW_CTRL)?);
            if len < free * CHIP_BUFFER {
                break;
            }
            if timer::now_us() > end {
                return Err(Error::NoBuffer);
            }
            timer::delay_us(200);
        }
        Ok(())
    }

    /// Sends 802.11 management frame `frame` (header included) from
    /// interface `vif` to station `sta` (`0xFF` for one the firmware does
    /// not know yet), as Linux's `rwnx_start_mgmt_xmit` does.
    ///
    /// # Errors
    ///
    /// [`Error::NoBuffer`] and the SDIO layer's.
    ///
    /// # Panics
    ///
    /// If `frame` does not fit in [`MAX_SEND`].
    pub fn send_frame(&mut self, vif: u8, sta: u8, frame: &[u8]) -> Result<(), Error> {
        let len = mgmt_frame(&mut self.tx, vif, sta, frame);
        self.wait_for_room(len)?;
        self.card
            .write_blocks(1, reg::WR_FIFO, false, &self.tx[..len])?;
        Ok(())
    }

    /// Sends `payload` (what follows an Ethernet header) from interface
    /// `vif` to station `sta`, addressed `dest` from `src` with Ethernet
    /// type `ethertype`: the firmware builds the 802.11 header, as for
    /// Linux's `rwnx_start_xmit`.
    ///
    /// # Errors
    ///
    /// [`Error::NoBuffer`] and the SDIO layer's.
    ///
    /// # Panics
    ///
    /// If `payload` does not fit in [`MAX_SEND`].
    pub fn send_data(
        &mut self,
        vif: u8,
        sta: u8,
        dest: [u8; 6],
        src: [u8; 6],
        ethertype: u16,
        payload: &[u8],
    ) -> Result<(), Error> {
        let len = data_frame(&mut self.tx, vif, sta, (dest, src, ethertype), payload);
        self.wait_for_room(len)?;
        self.card
            .write_blocks(1, reg::WR_FIFO, false, &self.tx[..len])?;
        Ok(())
    }

    /// Waits up to `timeout_us` for the chip to send something, reads it and
    /// calls `on_packet` with each packet in it.
    ///
    /// # Errors
    ///
    /// [`Error::Timeout`] if nothing comes, [`Error::Status`] and the SDIO
    /// layer's.
    pub fn poll(
        &mut self,
        timeout_us: u64,
        on_packet: impl FnMut(Packet<'_>),
    ) -> Result<(), Error> {
        receive(
            &mut self.card,
            self.rx,
            timer::now_us() + timeout_us,
            on_packet,
        )
    }
}

/// Waits until `end` for the chip to offer data, reads it into `buf` and
/// calls `on_packet` for each packet in it.
fn receive(
    card: &mut Card<'_>,
    buf: &mut [u8],
    end: u64,
    mut on_packet: impl FnMut(Packet<'_>),
) -> Result<(), Error> {
    let status = loop {
        let s = card.read_byte(1, reg::MISC_INT_STATUS)?;
        if s != 0 {
            break s;
        }
        if timer::now_us() > end {
            return Err(Error::Timeout);
        }
        timer::delay_us(100);
    };
    if status & 0x80 != 0 {
        let pending = card.read_byte(1, reg::INTR_PENDING)?;
        card.write_byte(1, reg::INTR_PENDING, pending & !1)?;
    }
    let len = match status {
        0x78 => {
            let len = usize::from(card.read_byte(1, reg::BYTEMODE_LEN)?) * 4;
            if len == 0 || len > sdio::MAX_BYTES || len > buf.len() {
                return Err(Error::Status(status));
            }
            card.read_bytes(1, reg::RD_FIFO, false, &mut buf[..len])?;
            len
        }
        1..=0x70 => {
            let len = usize::from(status) * usize::from(BLOCK);
            if len > buf.len() {
                return Err(Error::Status(status));
            }
            card.read_blocks(1, reg::RD_FIFO, false, &mut buf[..len])?;
            len
        }
        _ => return Err(Error::Status(status)),
    };
    for packet in packets(&buf[..len]) {
        on_packet(packet);
    }
    Ok(())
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

/// One packet from the chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packet<'a> {
    /// A message: its id and parameters.
    Message(u16, &'a [u8]),
    /// A received 802.11 frame: the [`RX_HEADER`]-byte receive header
    /// (or what there is of it), then the frame.
    Data(&'a [u8], &'a [u8]),
    /// Another configuration packet (type byte, then its bytes).
    Other(u8, &'a [u8]),
}

/// Lays out management frame `frame` for the air in `buf` as Linux's
/// `aicwf_sdio_aggr` does: the packet header (length of descriptor and
/// frame, type, CRC), the host descriptor, the frame, padding to 4 bytes,
/// then a 4-byte tail and padding to a whole block. Returns the length.
///
/// # Panics
///
/// If the result does not fit in `buf`.
#[must_use]
pub fn mgmt_frame(buf: &mut [u8], vif: u8, sta: u8, frame: &[u8]) -> usize {
    let body = HOST_DESC + frame.len();
    let total = 4 + body;
    let mut len = total.next_multiple_of(4);
    if !len.is_multiple_of(usize::from(BLOCK)) {
        len = (len + 4).next_multiple_of(usize::from(BLOCK));
    }
    let buf = &mut buf[..len];
    buf.fill(0);
    let [lo, hi, ..] = body.to_le_bytes();
    buf[0] = lo;
    buf[1] = hi & 0x0F;
    buf[2] = TYPE_DATA;
    buf[3] = crc8(&buf[..3]);
    let d = &mut buf[4..4 + HOST_DESC];
    let frame_len = u16::try_from(frame.len()).expect("frame too long");
    d[0..2].copy_from_slice(&frame_len.to_le_bytes());
    // Ethernet addresses and type stay zero for a management frame; then
    // queue, TID (none), interface, station, flags.
    d[22] = QUEUE_VO;
    d[23] = 0xFF;
    d[24] = vif;
    d[25] = sta;
    d[26..28].copy_from_slice(&TX_MGMT.to_le_bytes());
    buf[4 + HOST_DESC..total].copy_from_slice(frame);
    len
}

/// Lays out Ethernet payload `payload` for the air in `buf`, as
/// [`mgmt_frame`] but with the Ethernet header's fields (`dest`, `src`,
/// type) in the descriptor and no flags. Returns the length.
///
/// # Panics
///
/// If the result does not fit in `buf`.
#[must_use]
pub fn data_frame(
    buf: &mut [u8],
    vif: u8,
    sta: u8,
    (dest, src, ethertype): ([u8; 6], [u8; 6], u16),
    payload: &[u8],
) -> usize {
    let len = mgmt_frame(buf, vif, sta, payload);
    let d = &mut buf[4..4 + HOST_DESC];
    d[8..14].copy_from_slice(&dest);
    d[14..20].copy_from_slice(&src);
    // Big-endian, as it is on the wire; Linux copies it from the header.
    d[20..22].copy_from_slice(&ethertype.to_be_bytes());
    d[22] = QUEUE_BE;
    d[23] = 0;
    d[26..28].fill(0);
    len
}

/// The packets in one read from the chip, as Linux's
/// `aicwf_process_rxframes` walks it: one after another, each starting with
/// its length (0 ends the list) and type. A configuration packet (type bit
/// 4) takes its length rounded up to 4 plus a 4-byte header; a data packet
/// (a received 802.11 frame) its length plus a [`RX_HEADER`], rounded up to
/// 4.
pub fn packets(data: &[u8]) -> impl Iterator<Item = Packet<'_>> {
    let mut rest = data;
    core::iter::from_fn(move || {
        let len = usize::from(u16::from_le_bytes([*rest.first()?, *rest.get(1)?]));
        let kind = *rest.get(2)?;
        if len == 0 {
            return None;
        }
        let config = kind & 0x10 != 0;
        let size = if config {
            len.next_multiple_of(4) + 4
        } else {
            (len + RX_HEADER).next_multiple_of(4)
        };
        let packet = rest.get(..size).unwrap_or(rest);
        rest = rest.get(size..).unwrap_or(&[]);
        Some(if !config {
            let header = packet.get(..RX_HEADER).unwrap_or(packet);
            let frame = packet.get(RX_HEADER..RX_HEADER + len).unwrap_or(&[]);
            Packet::Data(header, frame)
        } else if let Some((id, params)) = parse_message(packet) {
            Packet::Message(id, &packet[params])
        } else {
            Packet::Other(kind, packet)
        })
    })
}

/// The messages among [`packets`].
pub fn messages(data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    packets(data).filter_map(|p| match p {
        Packet::Message(id, params) => Some((id, params)),
        _ => None,
    })
}

/// Parses one message as the chip sends it: SDIO header, then id,
/// destination, source, parameter length, a pattern word and the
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
    fn data_frame_carries_the_ethernet_header_in_the_descriptor() {
        let mut buf = [0xAA; 1024];
        let len = data_frame(&mut buf, 0, 2, ([1; 6], [2; 6], 0x0800), &[9; 20]);
        assert_eq!(len, 512);
        assert_eq!(buf[..3], [48, 0, TYPE_DATA]);
        assert_eq!(buf[4..6], [20, 0]);
        assert_eq!(buf[12..18], [1; 6]);
        assert_eq!(buf[18..24], [2; 6]);
        assert_eq!(buf[24..32], [8, 0, QUEUE_BE, 0, 0, 2, 0, 0]);
        assert_eq!(buf[32..52], [9; 20]);
    }

    #[test]
    fn mgmt_frame_has_header_descriptor_then_frame() {
        let mut buf = [0xAA; 1024];
        let frame = [0xB0; 30];
        let len = mgmt_frame(&mut buf, 1, 0xFF, &frame);
        assert_eq!(len, 512);
        assert_eq!(buf[..3], [58, 0, TYPE_DATA]);
        assert_eq!(buf[3], crc8(&buf[..3]));
        assert_eq!(buf[4..6], [30, 0]);
        assert_eq!(buf[26..32], [QUEUE_VO, 0xFF, 1, 0xFF, 8, 0]);
        assert_eq!(buf[32..62], frame);
        assert!(buf[62..512].iter().all(|&b| b == 0));
    }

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
            let mut buf = [0xAA; MAX_SEND];
            let len = frame(&mut buf, 0x400, 1, &[0x5A; 1032][..params]);
            assert_eq!(buf[..4], header, "{params} parameter bytes");
            assert_eq!(len % 512, 0);
        }
    }

    #[test]
    fn frames_a_memory_read() {
        let mut buf = [0xAA; MAX_SEND];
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
        let mut buf = [0; MAX_SEND];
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
    fn walks_messages_past_data_packets() {
        let mut data = [0u8; 256];
        // A message with 2 parameter bytes: 12 header bytes + 2 = 14, padded
        // to 16, plus the 4-byte SDIO header.
        data[..3].copy_from_slice(&[14, 0, 0x11]);
        data[4..6].copy_from_slice(&0x1004u16.to_le_bytes());
        data[10..12].copy_from_slice(&2u16.to_le_bytes());
        data[16..18].copy_from_slice(&[0xAB, 0xCD]);
        // A data packet: a 10-byte frame behind the 60-byte header.
        data[20..23].copy_from_slice(&[10, 0, 0x00]);
        // Another message, with none, then the end.
        let at = 20 + 72;
        data[at..at + 3].copy_from_slice(&[12, 0, 0x11]);
        data[at + 4..at + 6].copy_from_slice(&0x1001u16.to_le_bytes());
        let mut it = messages(&data);
        assert_eq!(it.next(), Some((0x1004, &[0xAB, 0xCD][..])));
        assert_eq!(it.next(), Some((0x1001, &[][..])));
        assert_eq!(it.next(), None);
    }

    #[test]
    fn decodes_revisions() {
        assert_eq!(revision(0x0003_0000), (3, false));
        assert_eq!(revision(0x00C7_0000), (7, true));
    }
}
