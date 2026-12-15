//! SD memory cards: identification, then 512-byte block reads and writes,
//! over any host controller that implements [`Bus`].
//!
//! [`Card::new`] takes the card through identification and leaves it
//! selected on a 4-bit bus, at high speed if it has it. [`Card::write`]
//! returns once the card has finished programming, so a write that
//! returned survives a power cut. [`Card::begin_write`] and
//! [`Card::poll_write`] do the same a step at a time, so a program that
//! must not stall (one moving audio) can write between its other work.
//!
//! Nothing here knows the RK3566: the controller is behind [`Bus`]
//! ([`crate::sdmmc::Host`] on this chip), so this module can move to a crate
//! shared with the other boards' HALs once a second one needs it. The order
//! of commands follows rpi-hal's `sdhost.rs`, tested on a Raspberry Pi, and
//! the SD Association's Physical Layer Simplified Specification.

use core::fmt;

/// Bytes in a block.
pub const BLOCK_SIZE: usize = BLOCK_LEN as usize;
const BLOCK_LEN: u16 = 512;
/// One block of the card.
pub type Block = [u8; BLOCK_SIZE];

/// The identification clock: at most 400 kHz.
const IDENT_HZ: u32 = 400_000;
/// The default-speed clock.
const DEFAULT_SPEED_HZ: u32 = 25_000_000;
/// The high-speed clock.
const HIGH_SPEED_HZ: u32 = 50_000_000;
/// The most blocks one command moves: 64 KiB, well inside a controller's
/// timeout for a transfer at the slowest clock.
const MAX_BLOCKS: usize = 128;
/// How long a card may take to power up (ACMD41) or to leave a busy state.
const READY_TIMEOUT_US: u64 = 1_000_000;

/// Card status (R1) bits.
const R1_APP_CMD: u32 = 1 << 5;
const R1_READY_FOR_DATA: u32 = 1 << 8;
const R1_STATE_SHIFT: u32 = 9;
const R1_STATE_TRAN: u32 = 4;
/// Card status bits that report an error with the previous command.
const R1_ERRORS: u32 = 0xFDF9_8008;

/// The response a command expects, as the SD specifications name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Response {
    /// No response (CMD0).
    None,
    /// 48 bits with a CRC: R1, R5, R6, R7.
    Short,
    /// R1 followed by a busy signal on data line 0 (CMD7, CMD12).
    ShortBusy,
    /// 48 bits without a valid CRC: R3, R4 (ACMD41, CMD5).
    ShortNoCrc,
    /// 136 bits: R2.
    Long,
}

/// The data a command moves.
pub enum Data<'a> {
    /// From the card into the buffer.
    Read(&'a mut [u8]),
    /// From the buffer to the card.
    Write(&'a [u8]),
}

/// An SD host controller, as the card protocol needs it: the controller
/// half of a driver. Responses come back as four words, least significant
/// first: word 0 alone for a short one, bits 127:0 of the register for a
/// long one (the CID or CSD, in the specification's bit numbering).
pub trait Bus {
    /// What a failed command or transfer reports.
    type Error: Copy + fmt::Debug;

    /// Whether `error` means the card did not answer at all.
    fn timed_out(error: &Self::Error) -> bool;

    /// Sends the 74 or more clocks a card needs after power-up, then command
    /// `index` (CMD0).
    ///
    /// # Errors
    ///
    /// The controller's.
    fn first_command(&mut self, index: u8, arg: u32) -> Result<[u32; 4], Self::Error>;

    /// Sends command `index` with `arg` and returns the response.
    ///
    /// # Errors
    ///
    /// The controller's.
    fn command(&mut self, index: u8, arg: u32, response: Response)
    -> Result<[u32; 4], Self::Error>;

    /// Sends command `index` and moves `data` in blocks of `block_size`
    /// bytes, returning once the data is over.
    ///
    /// # Errors
    ///
    /// The controller's.
    fn data_command(
        &mut self,
        index: u8,
        arg: u32,
        response: Response,
        data: Data<'_>,
        block_size: u16,
    ) -> Result<[u32; 4], Self::Error>;

    /// Sends write command `index` for `len` bytes in blocks of
    /// `block_size` without moving the data, and returns its response:
    /// [`Bus::push`] moves the data.
    ///
    /// # Errors
    ///
    /// The controller's.
    fn start_write(
        &mut self,
        index: u8,
        arg: u32,
        len: usize,
        block_size: u16,
    ) -> Result<[u32; 4], Self::Error>;

    /// Moves as much of `data`, the rest of a started write, as the
    /// controller takes now without waiting: the bytes it took.
    ///
    /// # Errors
    ///
    /// The controller's.
    fn push(&mut self, data: &[u8]) -> Result<usize, Self::Error>;

    /// Whether a started write's data is over: all sent and acknowledged.
    ///
    /// # Errors
    ///
    /// The controller's.
    fn write_over(&mut self) -> Result<bool, Self::Error>;

    /// Whether the card is busy (programming), holding data line 0 low.
    fn card_busy(&mut self) -> bool;

    /// Sets the card clock to at most `hz`, returning the rate it runs at.
    ///
    /// # Errors
    ///
    /// The controller's.
    fn set_clock(&mut self, hz: u32) -> Result<u32, Self::Error>;

    /// Sets the data bus to 4 lines, or back to 1.
    fn set_bus_width_4(&mut self, four: bool);

    /// A monotonic time in microseconds, for timeouts.
    fn now_us(&self) -> u64;

    /// Waits `us` microseconds.
    fn delay_us(&mut self, us: u64);
}

/// What can go wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// The controller reported an error.
    Bus(E),
    /// Nothing answered: no card in the slot.
    NoCard,
    /// The card is of a kind this driver does not handle.
    Unsupported(&'static str),
    /// The card reported an error in its status (R1).
    Card {
        /// The card status.
        status: u32,
    },
    /// The card did not get through a step in time.
    Timeout(&'static str),
    /// A transfer of no blocks, or past the end of the card.
    OutOfRange,
    /// A write begun with [`Card::begin_write`] has not finished.
    InProgress,
}

impl<E> From<E> for Error<E> {
    fn from(e: E) -> Self {
        Self::Bus(e)
    }
}

impl<E: fmt::Debug> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bus(e) => write!(f, "SD host: {e:?}"),
            Self::NoCard => f.write_str("no SD card"),
            Self::Unsupported(what) => write!(f, "unsupported SD card: {what}"),
            Self::Card { status } => write!(f, "SD card error (status {status:#010x})"),
            Self::Timeout(step) => write!(f, "SD card timed out: {step}"),
            Self::OutOfRange => f.write_str("SD transfer out of range"),
            Self::InProgress => f.write_str("an SD write is in progress"),
        }
    }
}

impl<E: fmt::Debug> core::error::Error for Error<E> {}

/// An SD card, selected and ready for block transfers.
pub struct Card<B> {
    bus: B,
    rca: u32,
    /// SDHC and SDXC cards are addressed in blocks, SDSC ones in bytes.
    block_addressed: bool,
    blocks: u64,
    high_speed: bool,
    clock_hz: u32,
    /// The write [`Card::begin_write`] began, until it finishes.
    stream: Option<Stream>,
}

/// A write that moves a step at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stream {
    start: u64,
    count: usize,
    /// Bytes handed to the controller.
    sent: usize,
    phase: Phase,
}

/// Where a [`Stream`] has got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Waiting for the card to be free, to send the command.
    Start,
    /// Moving the data.
    Data,
    /// Waiting for the last block's acknowledgement.
    Over,
    /// A multi-block write: waiting to send CMD12.
    Stop,
    /// Waiting for the card to finish programming.
    Programming,
}

/// What [`Card::poll_write`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Still writing: call again.
    Pending,
    /// The card has programmed the blocks.
    Done,
}

/// The most blocks [`Card::begin_write`] takes at once.
pub const MAX_STREAM_BLOCKS: usize = MAX_BLOCKS;
/// The most bytes one [`Card::poll_write`] hands the controller. The
/// RK3566 writes its FIFO more slowly than a 12 MHz card empties it, so the
/// FIFO never fills: without a limit one poll would move a whole write
/// (21 ms for 32 KiB, measured). A block takes about 0.35 ms.
const PUSH_BYTES: usize = BLOCK_SIZE;

impl<B: Bus> Card<B> {
    /// Initializes the card on `bus`, which must be reset, with the card
    /// clock at most 400 kHz and a 1-bit bus.
    ///
    /// # Errors
    ///
    /// [`Error::NoCard`] if nothing answers, or another [`Error`] if the
    /// card fails a step.
    pub fn new(bus: B) -> Result<Self, Error<B::Error>> {
        let mut card = Self {
            bus,
            rca: 0,
            block_addressed: true,
            blocks: 0,
            high_speed: false,
            clock_hz: 0,
            stream: None,
        };
        card.identify()?;
        Ok(card)
    }

    /// The card's size in blocks.
    #[must_use]
    pub fn blocks(&self) -> u64 {
        self.blocks
    }

    /// Whether the card switched to high speed.
    #[must_use]
    pub fn high_speed(&self) -> bool {
        self.high_speed
    }

    /// The card clock, in Hz.
    #[must_use]
    pub fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// The controller.
    pub fn bus(&mut self) -> &mut B {
        &mut self.bus
    }

    /// Reads `buf.len()` blocks starting at block `start`.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the end of the card (or for no blocks),
    /// or the [`Error`] of a failed transfer.
    pub fn read(&mut self, start: u64, buf: &mut [Block]) -> Result<(), Error<B::Error>> {
        self.idle()?;
        self.address(start, buf.len())?;
        let mut at = start;
        for chunk in buf.chunks_mut(MAX_BLOCKS) {
            self.read_once(at, chunk)?;
            at += chunk.len() as u64;
        }
        Ok(())
    }

    /// Writes `buf` to the card starting at block `start`, and returns once
    /// the card has finished programming it.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the end of the card (or for no blocks),
    /// or the [`Error`] of a failed transfer.
    pub fn write(&mut self, start: u64, buf: &[Block]) -> Result<(), Error<B::Error>> {
        self.idle()?;
        self.address(start, buf.len())?;
        let mut at = start;
        for chunk in buf.chunks(MAX_BLOCKS) {
            self.write_once(at, chunk)?;
            at += chunk.len() as u64;
        }
        Ok(())
    }

    /// Begins writing `count` blocks at block `start`, at most
    /// [`MAX_STREAM_BLOCKS`], without waiting for anything: call
    /// [`Card::poll_write`] with the blocks until it reports them done.
    ///
    /// # Errors
    ///
    /// [`Error::InProgress`] while another write is unfinished, and
    /// [`Error::OutOfRange`] for no blocks, too many, or past the end.
    pub fn begin_write(&mut self, start: u64, count: usize) -> Result<(), Error<B::Error>> {
        self.idle()?;
        if count > MAX_STREAM_BLOCKS {
            return Err(Error::OutOfRange);
        }
        self.address(start, count)?;
        self.stream = Some(Stream {
            start,
            count,
            sent: 0,
            phase: Phase::Start,
        });
        Ok(())
    }

    /// Moves the write [`Card::begin_write`] began as far as it goes now,
    /// without waiting: `data` must be the same blocks on every call. Done
    /// once the card has programmed them; with nothing begun, done at once.
    ///
    /// # Errors
    ///
    /// The [`Error`] of a failed transfer, which ends the write.
    ///
    /// # Panics
    ///
    /// If `data` is not as many blocks as were begun.
    pub fn poll_write(&mut self, data: &[Block]) -> Result<Progress, Error<B::Error>> {
        let Some(mut stream) = self.stream else {
            return Ok(Progress::Done);
        };
        assert_eq!(data.len(), stream.count, "the blocks begun");
        match self.step(&mut stream, data.as_flattened()) {
            Ok(Progress::Pending) => {
                self.stream = Some(stream);
                Ok(Progress::Pending)
            }
            Ok(Progress::Done) => {
                self.stream = None;
                Ok(Progress::Done)
            }
            Err(e) => {
                self.stream = None;
                // Leave the card ready for the next command, if it will.
                if stream.count > 1 && stream.phase != Phase::Start {
                    self.bus.command(12, 0, Response::Short).ok();
                }
                Err(e)
            }
        }
    }

    /// Whether a write begun with [`Card::begin_write`] is unfinished.
    #[must_use]
    pub fn writing(&self) -> bool {
        self.stream.is_some()
    }

    fn idle(&self) -> Result<(), Error<B::Error>> {
        if self.stream.is_some() {
            return Err(Error::InProgress);
        }
        Ok(())
    }

    /// One step of a [`Stream`], or several while none has to wait.
    fn step(&mut self, s: &mut Stream, bytes: &[u8]) -> Result<Progress, Error<B::Error>> {
        let multi = s.count > 1;
        loop {
            match s.phase {
                Phase::Start => {
                    if self.bus.card_busy() {
                        return Ok(Progress::Pending);
                    }
                    let addr = self.address(s.start, s.count)?;
                    let status = self.bus.start_write(
                        if multi { 25 } else { 24 },
                        addr,
                        bytes.len(),
                        BLOCK_LEN,
                    )?[0];
                    if status & R1_ERRORS != 0 {
                        return Err(Error::Card { status });
                    }
                    s.phase = Phase::Data;
                }
                Phase::Data => {
                    let end = (s.sent + PUSH_BYTES).min(bytes.len());
                    s.sent += self.bus.push(&bytes[s.sent..end])?;
                    if s.sent < bytes.len() {
                        return Ok(Progress::Pending);
                    }
                    s.phase = Phase::Over;
                }
                Phase::Over => {
                    if !self.bus.write_over()? {
                        return Ok(Progress::Pending);
                    }
                    s.phase = if multi {
                        Phase::Stop
                    } else {
                        Phase::Programming
                    };
                }
                Phase::Stop => {
                    // Sent once the card has taken the last block, so the
                    // controller does not hold it until then.
                    if self.bus.card_busy() {
                        return Ok(Progress::Pending);
                    }
                    let status = self.bus.command(12, 0, Response::Short)?[0];
                    if status & R1_ERRORS != 0 {
                        return Err(Error::Card { status });
                    }
                    s.phase = Phase::Programming;
                }
                Phase::Programming => {
                    if self.bus.card_busy() {
                        return Ok(Progress::Pending);
                    }
                    let status = self.command_r1(13, self.rca << 16, Response::Short)?;
                    let ready = status & R1_READY_FOR_DATA != 0
                        && (status >> R1_STATE_SHIFT) & 0xF == R1_STATE_TRAN;
                    return Ok(if ready {
                        Progress::Done
                    } else {
                        Progress::Pending
                    });
                }
            }
        }
    }

    /// One read command, of at most [`MAX_BLOCKS`].
    fn read_once(&mut self, start: u64, buf: &mut [Block]) -> Result<(), Error<B::Error>> {
        let addr = self.address(start, buf.len())?;
        let multi = buf.len() > 1;
        let data = Data::Read(buf.as_flattened_mut());
        let status = self.bus.data_command(
            if multi { 18 } else { 17 },
            addr,
            Response::Short,
            data,
            BLOCK_LEN,
        );
        self.finish(multi, status)
    }

    /// One write command, of at most [`MAX_BLOCKS`], and the wait for the
    /// card to program it.
    fn write_once(&mut self, start: u64, buf: &[Block]) -> Result<(), Error<B::Error>> {
        let addr = self.address(start, buf.len())?;
        let multi = buf.len() > 1;
        let status = self.bus.data_command(
            if multi { 25 } else { 24 },
            addr,
            Response::Short,
            Data::Write(buf.as_flattened()),
            BLOCK_LEN,
        );
        self.finish(multi, status)?;
        self.wait_ready("write (programming)")
    }

    /// Checks a transfer of `count` blocks from `start` and returns the card
    /// address of `start`.
    fn address(&self, start: u64, count: usize) -> Result<u32, Error<B::Error>> {
        let count = u64::try_from(count).map_err(|_| Error::OutOfRange)?;
        if count == 0 || start.saturating_add(count) > self.blocks {
            return Err(Error::OutOfRange);
        }
        let addr = if self.block_addressed {
            start
        } else {
            start * u64::from(BLOCK_LEN)
        };
        u32::try_from(addr).map_err(|_| Error::OutOfRange)
    }

    /// Ends a transfer: stops a multi-block one (CMD12) even if it failed,
    /// then reports the first error.
    fn finish(
        &mut self,
        multi: bool,
        transfer: Result<[u32; 4], B::Error>,
    ) -> Result<(), Error<B::Error>> {
        let stop = if multi {
            self.bus.command(12, 0, Response::ShortBusy).map(|r| r[0])
        } else {
            Ok(0)
        };
        let status = transfer?[0];
        if status & R1_ERRORS != 0 {
            return Err(Error::Card { status });
        }
        // CMD12's status reports errors in the transfer it stopped
        // (OUT_OF_RANGE past the end of an SDSC card, say).
        let stop = stop?;
        if stop & R1_ERRORS != 0 {
            return Err(Error::Card { status: stop });
        }
        Ok(())
    }

    /// A command with an R1 response, failing on the card's error bits.
    fn command_r1(
        &mut self,
        index: u8,
        arg: u32,
        response: Response,
    ) -> Result<u32, Error<B::Error>> {
        let status = self.bus.command(index, arg, response)?[0];
        if status & R1_ERRORS != 0 {
            return Err(Error::Card { status });
        }
        Ok(status)
    }

    /// Application command `index` (CMD55 first), returning its response.
    fn app_command(
        &mut self,
        index: u8,
        arg: u32,
        response: Response,
    ) -> Result<u32, Error<B::Error>> {
        let status = self.command_r1(55, self.rca << 16, Response::Short)?;
        if status & R1_APP_CMD == 0 {
            return Err(Error::Unsupported("no application commands (CMD55)"));
        }
        Ok(self.bus.command(index, arg, response)?[0])
    }

    fn identify(&mut self) -> Result<(), Error<B::Error>> {
        self.clock_hz = self.bus.set_clock(IDENT_HZ)?;
        self.bus.set_bus_width_4(false);
        // A card just powered needs 1 ms before its first command.
        self.bus.delay_us(1000);
        self.bus.first_command(0, 0)?;
        // CMD8: only version 2.00 cards answer, echoing the check pattern.
        let v2 = match self.bus.command(8, 0x1AA, Response::Short) {
            Ok(r7) if r7[0] & 0xFFF == 0x1AA => true,
            Ok(_) => return Err(Error::Unsupported("bad CMD8 echo")),
            Err(e) if B::timed_out(&e) => false,
            Err(e) => return Err(e.into()),
        };
        // ACMD41 until the card leaves busy: 3.2-3.4 V, and high capacity
        // if the card has it.
        let arg = 0x0030_0000 | if v2 { 1 << 30 } else { 0 };
        let deadline = self.bus.now_us() + READY_TIMEOUT_US;
        let ocr = loop {
            let ocr = match self.app_command(41, arg, Response::ShortNoCrc) {
                Ok(ocr) => ocr,
                Err(Error::Bus(e)) if B::timed_out(&e) => return Err(Error::NoCard),
                Err(e) => return Err(e),
            };
            if ocr & (1 << 31) != 0 {
                break ocr;
            }
            if self.bus.now_us() > deadline {
                return Err(Error::Timeout("card power-up (ACMD41)"));
            }
            self.bus.delay_us(10_000);
        };
        self.block_addressed = ocr & (1 << 30) != 0;

        self.bus.command(2, 0, Response::Long)?;
        self.rca = self.bus.command(3, 0, Response::Short)?[0] >> 16;
        let csd = self.bus.command(9, self.rca << 16, Response::Long)?;
        self.blocks = csd_blocks(&csd).ok_or(Error::Unsupported("CSD structure"))?;

        self.command_r1(7, self.rca << 16, Response::ShortBusy)?;
        self.wait_ready("select (CMD7)")?;
        self.clock_hz = self.bus.set_clock(DEFAULT_SPEED_HZ)?;
        let status = self.app_command(6, 2, Response::Short)?;
        if status & R1_ERRORS != 0 {
            return Err(Error::Card { status });
        }
        self.bus.set_bus_width_4(true);
        if !self.block_addressed {
            self.command_r1(16, u32::from(BLOCK_LEN), Response::Short)?;
        }
        // CMD6 came with version 1.10 of the specification; every card that
        // answers CMD8 has it.
        if v2 && self.switch_high_speed()? {
            self.high_speed = true;
            self.clock_hz = self.bus.set_clock(HIGH_SPEED_HZ)?;
        }
        Ok(())
    }

    /// Asks the card for high speed (CMD6), returning whether it switched.
    fn switch_high_speed(&mut self) -> Result<bool, Error<B::Error>> {
        // The switch status is 64 bytes.
        let mut status = [0u8; 64];
        // Mode 1 (switch), function group 1 to function 1 (high speed).
        let r1 =
            self.bus
                .data_command(6, 0x80FF_FFF1, Response::Short, Data::Read(&mut status), 64)?[0];
        if r1 & R1_ERRORS != 0 {
            return Err(Error::Card { status: r1 });
        }
        // Bits 379:376 of the 512-bit status: function group 1's result.
        Ok(status[16] & 0xF == 1)
    }

    /// Polls CMD13 until the card is in the transfer state and ready for
    /// data: after a write, once it has finished programming.
    fn wait_ready(&mut self, step: &'static str) -> Result<(), Error<B::Error>> {
        let deadline = self.bus.now_us() + READY_TIMEOUT_US;
        loop {
            let status = self.command_r1(13, self.rca << 16, Response::Short)?;
            if status & R1_READY_FOR_DATA != 0 && (status >> R1_STATE_SHIFT) & 0xF == R1_STATE_TRAN
            {
                return Ok(());
            }
            if self.bus.now_us() > deadline {
                return Err(Error::Timeout(step));
            }
        }
    }
}

/// Bits `hi` to `lo` of a 128-bit register, given least significant word
/// first.
fn bits(reg: &[u32; 4], hi: u32, lo: u32) -> u32 {
    (lo..=hi).rev().fold(0, |v, bit| {
        (v << 1) | ((reg[(bit / 32) as usize] >> (bit % 32)) & 1)
    })
}

/// The card's size in blocks, from its CSD; `None` for an unknown CSD
/// version.
fn csd_blocks(csd: &[u32; 4]) -> Option<u64> {
    match bits(csd, 127, 126) {
        // Version 1.0 (SDSC): (C_SIZE + 1) << (C_SIZE_MULT + 2) blocks of
        // 2^READ_BL_LEN bytes.
        0 => {
            let c_size = u64::from(bits(csd, 73, 62));
            let mult = bits(csd, 49, 47);
            let block_len = bits(csd, 83, 80);
            Some(((c_size + 1) << (mult + 2)) << block_len >> 9)
        }
        // Version 2.0 (SDHC, SDXC): (C_SIZE + 1) * 512 KiB.
        1 => Some((u64::from(bits(csd, 69, 48)) + 1) * 1024),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::{collections::BTreeMap, vec::Vec};

    /// What the simulated card's controller reports.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ModelError {
        Timeout,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum State {
        Idle,
        Ready,
        Ident,
        Stby,
        Tran,
        Prg,
    }

    /// An SD card and its controller: enough of the specification's state
    /// machine to check the commands the driver sends.
    #[expect(clippy::struct_excessive_bools, reason = "a card's independent traits")]
    struct Model {
        /// Whether a card is in the slot.
        present: bool,
        /// Version 2.00 or later, answering CMD8.
        v2: bool,
        /// Block-addressed (SDHC); an SDSC card takes byte addresses.
        sdhc: bool,
        high_speed: bool,
        size_blocks: u64,
        data: BTreeMap<u64, Block>,
        state: State,
        app: bool,
        rca: u32,
        /// ACMD41s left before the card reports powered up.
        busy_polls: u32,
        /// CMD13s left before a write finishes programming.
        programming: u32,
        width4: bool,
        clock_hz: u32,
        now: u64,
        /// Every command, in order.
        log: Vec<u8>,
        /// R1 error bits to set on the next status.
        pending_error: u32,
        /// A started write: its command, first block, length and the data
        /// pushed so far.
        started: Option<(u8, u64, usize, Vec<u8>)>,
        /// The most bytes one push takes, as a controller's FIFO would.
        fifo: usize,
    }

    impl Model {
        fn sdhc(size_blocks: u64) -> Self {
            Self {
                present: true,
                v2: true,
                sdhc: true,
                high_speed: true,
                size_blocks,
                data: BTreeMap::new(),
                state: State::Idle,
                app: false,
                rca: 0x1234,
                busy_polls: 3,
                programming: 0,
                width4: false,
                clock_hz: 0,
                now: 0,
                log: Vec::new(),
                pending_error: 0,
                started: None,
                fifo: 64,
            }
        }

        fn sdsc() -> Self {
            Self {
                v2: false,
                sdhc: false,
                high_speed: false,
                // C_SIZE 4095, C_SIZE_MULT 7, READ_BL_LEN 9: 1 GiB.
                size_blocks: 4096 << 9,
                ..Self::sdhc(0)
            }
        }

        fn r1(&mut self) -> u32 {
            let state = match self.state {
                State::Idle => 0,
                State::Ready => 1,
                State::Ident => 2,
                State::Stby => 3,
                State::Tran => 4,
                State::Prg => 7,
            };
            let ready = if self.state == State::Tran {
                R1_READY_FOR_DATA
            } else {
                0
            };
            let app = if self.app { R1_APP_CMD } else { 0 };
            (state << R1_STATE_SHIFT) | ready | app | core::mem::take(&mut self.pending_error)
        }

        fn csd(&self) -> [u32; 4] {
            let mut csd = [0u32; 4];
            let mut set = |hi: u32, lo: u32, value: u64| {
                for bit in lo..=hi {
                    if value >> (bit - lo) & 1 != 0 {
                        csd[(bit / 32) as usize] |= 1 << (bit % 32);
                    }
                }
            };
            if self.sdhc {
                set(127, 126, 1);
                set(69, 48, self.size_blocks / 1024 - 1);
            } else {
                set(83, 80, 9);
                set(73, 62, 4095);
                set(49, 47, 7);
            }
            csd
        }

        /// The block a data command's address names, checking the
        /// addressing mode.
        fn block(&self, addr: u32) -> u64 {
            if self.sdhc {
                u64::from(addr)
            } else {
                assert_eq!(addr % 512, 0, "SDSC address not block aligned");
                u64::from(addr) / 512
            }
        }

        fn answer(&mut self, index: u8, arg: u32) -> Result<[u32; 4], ModelError> {
            self.log.push(index);
            self.now += 10;
            // CMD0 expects no answer, so an empty slot shows only after it.
            if !self.present && index != 0 {
                return Err(ModelError::Timeout);
            }
            let app = core::mem::take(&mut self.app);
            let r = match (app, index) {
                (_, 0) => {
                    self.state = State::Idle;
                    0
                }
                (false, 8) if self.v2 => arg & 0xFFF,
                (false, 8) => return Err(ModelError::Timeout),
                (_, 55) => {
                    assert!(
                        self.state == State::Idle || arg >> 16 == self.rca,
                        "CMD55 RCA"
                    );
                    self.app = true;
                    self.r1()
                }
                (true, 41) => {
                    if self.busy_polls > 0 {
                        self.busy_polls -= 1;
                        0x00FF_8000
                    } else {
                        self.state = State::Ready;
                        let ccs = if self.sdhc && arg & (1 << 30) != 0 {
                            1 << 30
                        } else {
                            0
                        };
                        (1 << 31) | ccs | 0x00FF_8000
                    }
                }
                (false, 2) => {
                    assert_eq!(self.state, State::Ready);
                    self.state = State::Ident;
                    return Ok([1, 2, 3, 4]);
                }
                (false, 3) => {
                    self.state = State::Stby;
                    self.rca << 16
                }
                (false, 9) => {
                    assert_eq!(arg >> 16, self.rca);
                    return Ok(self.csd());
                }
                (false, 7) => {
                    assert_eq!(arg >> 16, self.rca);
                    let r = self.r1();
                    self.state = State::Tran;
                    r
                }
                (true, 6) => {
                    assert_eq!(self.state, State::Tran);
                    assert_eq!(arg, 2, "4-bit bus");
                    self.width4 = true;
                    self.r1()
                }
                (false, 6 | 17 | 18 | 24 | 25) => {
                    assert_eq!(self.state, State::Tran, "CMD{index} outside transfer");
                    self.r1()
                }
                (false, 16) => {
                    assert_eq!(arg, 512);
                    self.r1()
                }
                (false, 13) => {
                    assert_eq!(arg >> 16, self.rca);
                    if self.state == State::Prg {
                        if self.programming == 0 {
                            self.state = State::Tran;
                        } else {
                            self.programming -= 1;
                        }
                    }
                    self.r1()
                }
                (false, 12) => {
                    let r = self.r1();
                    if self.state == State::Tran && self.log.iter().rev().nth(1) == Some(&25) {
                        self.state = State::Prg;
                        self.programming = 2;
                    }
                    r
                }
                (app, index) => panic!("unexpected command {index} (app {app})"),
            };
            Ok([r, 0, 0, 0])
        }
    }

    impl Bus for &mut Model {
        type Error = ModelError;

        fn timed_out(error: &ModelError) -> bool {
            *error == ModelError::Timeout
        }

        fn first_command(&mut self, index: u8, arg: u32) -> Result<[u32; 4], ModelError> {
            assert!(self.clock_hz <= 400_000, "first command above 400 kHz");
            self.answer(index, arg)
        }

        fn command(
            &mut self,
            index: u8,
            arg: u32,
            response: Response,
        ) -> Result<[u32; 4], ModelError> {
            let expected = match index {
                0 => Response::None,
                2 | 9 => Response::Long,
                41 => Response::ShortNoCrc,
                // R1b, which a step-at-a-time write takes as R1 for CMD12
                // and then waits for the busy signal itself.
                7 => Response::ShortBusy,
                12 if response != Response::Short => Response::ShortBusy,
                _ => Response::Short,
            };
            assert_eq!(response, expected, "CMD{index}'s response type");
            assert!(self.started.is_none(), "CMD{index} during a write's data");
            self.answer(index, arg)
        }

        fn data_command(
            &mut self,
            index: u8,
            arg: u32,
            response: Response,
            data: Data<'_>,
            block_size: u16,
        ) -> Result<[u32; 4], ModelError> {
            assert_eq!(response, Response::Short);
            assert!(self.width4, "data before the 4-bit bus");
            let r = self.answer(index, arg)?;
            match (index, data) {
                (6, Data::Read(buf)) => {
                    assert_eq!((buf.len(), block_size), (64, 64));
                    buf.fill(0);
                    buf[16] = u8::from(self.high_speed);
                }
                (17 | 18, Data::Read(buf)) => {
                    assert_eq!(block_size, 512);
                    assert_eq!(index == 18, buf.len() > 512, "CMD17 for one block only");
                    let first = self.block(arg);
                    for (i, chunk) in buf.chunks_mut(512).enumerate() {
                        let block = first + i as u64;
                        if block >= self.size_blocks {
                            self.pending_error = 1 << 31;
                            break;
                        }
                        chunk.copy_from_slice(&self.data.get(&block).copied().unwrap_or([0; 512]));
                    }
                }
                (24 | 25, Data::Write(buf)) => {
                    assert_eq!(block_size, 512);
                    assert_eq!(index == 25, buf.len() > 512, "CMD24 for one block only");
                    let first = self.block(arg);
                    for (i, chunk) in buf.chunks(512).enumerate() {
                        self.data
                            .insert(first + i as u64, chunk.try_into().unwrap());
                    }
                    if index == 24 {
                        self.state = State::Prg;
                        self.programming = 2;
                    }
                }
                (index, _) => panic!("unexpected data command {index}"),
            }
            Ok(r)
        }

        fn start_write(
            &mut self,
            index: u8,
            arg: u32,
            len: usize,
            block_size: u16,
        ) -> Result<[u32; 4], ModelError> {
            assert_eq!(block_size, 512);
            assert!(self.started.is_none(), "a write over another");
            assert!(!self.card_busy(), "a write while the card is busy");
            assert_eq!(index == 25, len > 512, "CMD24 for one block only");
            let r = self.answer(index, arg)?;
            self.started = Some((index, self.block(arg), len, Vec::new()));
            Ok(r)
        }

        fn push(&mut self, data: &[u8]) -> Result<usize, ModelError> {
            let fifo = self.fifo;
            let (_, _, len, buf) = self.started.as_mut().expect("push without a write");
            let n = data.len().min(fifo).min(*len - buf.len());
            buf.extend_from_slice(&data[..n]);
            Ok(n)
        }

        fn write_over(&mut self) -> Result<bool, ModelError> {
            let Some((_, _, len, buf)) = &self.started else {
                panic!("write_over without a write");
            };
            if buf.len() < *len {
                return Ok(false);
            }
            let (index, first, _, buf) = self.started.take().unwrap();
            for (i, chunk) in buf.chunks(512).enumerate() {
                self.data
                    .insert(first + i as u64, chunk.try_into().unwrap());
            }
            if index == 24 {
                self.state = State::Prg;
                self.programming = 2;
            }
            Ok(true)
        }

        fn card_busy(&mut self) -> bool {
            if self.state != State::Prg {
                return false;
            }
            if self.programming == 0 {
                self.state = State::Tran;
                return false;
            }
            self.programming -= 1;
            true
        }

        fn set_clock(&mut self, hz: u32) -> Result<u32, ModelError> {
            // A controller that tops out at 12 MHz, as the RK3566's from its
            // 24 MHz oscillator.
            self.clock_hz = hz.min(12_000_000);
            Ok(self.clock_hz)
        }

        fn set_bus_width_4(&mut self, four: bool) {
            assert!(!four || self.width4, "4-bit host before the card (ACMD6)");
        }

        fn now_us(&self) -> u64 {
            self.now
        }

        fn delay_us(&mut self, us: u64) {
            self.now += us;
        }
    }

    /// How many times the log has command `index`.
    fn times(log: &[u8], index: u8) -> usize {
        log.split(|&c| c == index).count() - 1
    }

    fn pattern(seed: u8) -> Block {
        core::array::from_fn(|i| i.to_le_bytes()[0].wrapping_mul(31).wrapping_add(seed))
    }

    #[test]
    fn an_sdhc_card_comes_up_on_4_bits_at_high_speed() {
        let mut model = Model::sdhc(30_000 * 1024);
        let card = Card::new(&mut model).unwrap();
        assert_eq!(card.blocks(), 30_000 * 1024);
        assert!(card.high_speed());
        assert_eq!(card.clock_hz(), 12_000_000);
        assert_eq!(
            model.log,
            [
                0, 8, 55, 41, 55, 41, 55, 41, 55, 41, 2, 3, 9, 7, 13, 55, 6, 6
            ]
        );
        assert_eq!(model.state, State::Tran);
    }

    #[test]
    fn blocks_written_read_back() {
        let mut model = Model::sdhc(1024 * 1024);
        let mut card = Card::new(&mut model).unwrap();
        let blocks = [pattern(1), pattern(2), pattern(3)];
        card.write(100, &blocks[..1]).unwrap();
        card.write(200, &blocks).unwrap();
        let mut one = [[0; 512]];
        card.read(100, &mut one).unwrap();
        assert_eq!(one[0], blocks[0]);
        let mut three = [[0; 512]; 3];
        card.read(200, &mut three).unwrap();
        assert_eq!(three, blocks);
        assert_eq!(model.data.len(), 4);
    }

    #[test]
    fn large_transfers_go_in_pieces() {
        let mut model = Model::sdhc(1024 * 1024);
        let mut card = Card::new(&mut model).unwrap();
        let blocks: Vec<Block> = (0..300u32).map(|i| pattern(i.to_le_bytes()[0])).collect();
        card.write(1000, &blocks).unwrap();
        let mut back = std::vec![[0; 512]; 300];
        card.read(1000, &mut back).unwrap();
        assert_eq!(back, blocks);
        // 128, 128 and 44 blocks each way.
        assert_eq!(times(&model.log, 25), 3);
        assert_eq!(times(&model.log, 18), 3);
    }

    #[test]
    fn a_write_returns_after_programming() {
        let mut model = Model::sdhc(1024 * 1024);
        let mut card = Card::new(&mut model).unwrap();
        card.write(5, &[pattern(9), pattern(8)]).unwrap();
        // CMD25, CMD12, then CMD13 until the card is out of programming.
        let tail = &model.log[model.log.len() - 5..];
        assert_eq!(tail, [25, 12, 13, 13, 13]);
        assert_eq!(model.state, State::Tran);
    }

    #[test]
    fn an_sdsc_card_takes_byte_addresses() {
        let mut model = Model::sdsc();
        let mut card = Card::new(&mut model).unwrap();
        assert_eq!(card.blocks(), 4096 << 9);
        assert!(!card.high_speed());
        card.write(7, &[pattern(4)]).unwrap();
        let mut back = [[0; 512]];
        card.read(7, &mut back).unwrap();
        assert_eq!(back[0], pattern(4));
        assert!(model.log.contains(&16), "SDSC sets its block length");
        // ACMD6 (the bus width) only; no CMD6 (high speed).
        assert_eq!(times(&model.log, 6), 1);
    }

    #[test]
    fn transfers_past_the_end_are_refused() {
        let mut model = Model::sdhc(1024);
        let mut card = Card::new(&mut model).unwrap();
        let mut two = [[0; 512]; 2];
        assert_eq!(card.read(1023, &mut two), Err(Error::OutOfRange));
        assert_eq!(card.write(0, &[]), Err(Error::OutOfRange));
        card.read(1022, &mut two).unwrap();
    }

    #[test]
    fn a_card_error_in_the_stop_status_is_reported() {
        let mut model = Model::sdhc(1024);
        let mut card = Card::new(&mut model).unwrap();
        // The card is smaller than its CSD says: the read runs off its end.
        card.blocks = 2048;
        let mut two = [[0; 512]; 2];
        assert_eq!(
            card.read(1023, &mut two),
            Err(Error::Card {
                status: (1 << 31) | (4 << 9) | R1_READY_FOR_DATA
            })
        );
        // The card is still usable.
        card.read(0, &mut two).unwrap();
    }

    #[test]
    fn an_empty_slot_reports_no_card() {
        let mut model = Model {
            present: false,
            ..Model::sdhc(1024)
        };
        assert_eq!(Card::new(&mut model).err(), Some(Error::NoCard));
    }

    #[test]
    fn a_card_that_stays_busy_times_out() {
        let mut model = Model {
            busy_polls: u32::MAX,
            ..Model::sdhc(1024)
        };
        assert_eq!(
            Card::new(&mut model).err(),
            Some(Error::Timeout("card power-up (ACMD41)"))
        );
    }

    /// Polls a begun write to the end: how many polls it took.
    fn poll_to_done(card: &mut Card<&mut Model>, data: &[Block]) -> usize {
        for polls in 1..10_000 {
            if card.poll_write(data).unwrap() == Progress::Done {
                return polls;
            }
        }
        panic!("the write never finished");
    }

    #[test]
    fn a_write_moves_a_step_at_a_time() {
        let mut model = Model::sdhc(1024 * 1024);
        let mut card = Card::new(&mut model).unwrap();
        let blocks: Vec<Block> = (0..3).map(pattern).collect();
        card.begin_write(300, 3).unwrap();
        assert!(card.writing());
        // 1536 bytes, 64 a poll.
        assert!(poll_to_done(&mut card, &blocks) > 24);
        assert!(!card.writing());
        let mut back = [[0; 512]; 3];
        card.read(300, &mut back).unwrap();
        assert_eq!(back.as_slice(), blocks.as_slice());
        let log = &model.log;
        let at = log.iter().rposition(|&c| c == 25).unwrap();
        assert_eq!(&log[at..at + 3], [25, 12, 13], "stop, then status");
    }

    #[test]
    fn a_one_block_write_needs_no_stop() {
        let mut model = Model::sdhc(1024 * 1024);
        let mut card = Card::new(&mut model).unwrap();
        card.begin_write(9, 1).unwrap();
        poll_to_done(&mut card, &[pattern(5)]);
        assert_eq!(model.data[&9], pattern(5));
        assert_eq!(times(&model.log, 12), 0);
        assert_eq!(model.log.last(), Some(&13));
    }

    #[test]
    fn writes_follow_each_other_after_programming() {
        let mut model = Model::sdhc(1024 * 1024);
        let mut card = Card::new(&mut model).unwrap();
        for i in 0..4u8 {
            card.begin_write(u64::from(i) * 2, 2).unwrap();
            poll_to_done(&mut card, &[pattern(i), pattern(i + 10)]);
        }
        assert_eq!(model.data.len(), 8);
        assert_eq!(model.data[&7], pattern(13));
    }

    #[test]
    fn nothing_else_runs_during_a_write() {
        let mut model = Model::sdhc(1024 * 1024);
        let mut card = Card::new(&mut model).unwrap();
        card.begin_write(0, 2).unwrap();
        let mut one = [[0; 512]];
        assert_eq!(card.read(0, &mut one), Err(Error::InProgress));
        assert_eq!(card.write(0, &one), Err(Error::InProgress));
        assert_eq!(card.begin_write(4, 1), Err(Error::InProgress));
        poll_to_done(&mut card, &[pattern(1), pattern(2)]);
        card.read(0, &mut one).unwrap();
        assert_eq!(
            card.begin_write(0, MAX_STREAM_BLOCKS + 1),
            Err(Error::OutOfRange)
        );
    }

    #[test]
    fn csd_sizes() {
        let model = Model::sdhc(62_521_344);
        assert_eq!(csd_blocks(&model.csd()), Some(62_521_344));
        let model = Model::sdsc();
        assert_eq!(csd_blocks(&model.csd()), Some(4096 << 9));
        assert_eq!(csd_blocks(&[0, 0, 0, 2 << 30]), None);
    }
}
