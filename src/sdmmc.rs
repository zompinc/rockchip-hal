//! The Synopsys `DesignWare` SD/MMC host controllers ("dw-mshc"), polled.
//!
//! The RK3566 has three: SDMMC0 (the SD card slot), SDMMC1 (the Wi-Fi
//! module's SDIO bus on the ZERO 3W) and SDMMC2. This driver sends commands,
//! reads their responses and moves their data through the FIFO, polled (no
//! DMA). Register map from Linux's `dw_mmc.h`.

pub use crate::sd::{Data, Response};
use crate::{cru, grf, mmio, sd, timer};

/// Base address of SDMMC0.
pub const SDMMC0_BASE: usize = 0xFE2B_0000;
/// Base address of SDMMC1.
pub const SDMMC1_BASE: usize = 0xFE2C_0000;

/// The controller's clock: [`cru::sdmmc_clock_24m`]'s 24 MHz, halved inside
/// the controller on Rockchip (Linux's `RK3288_CLKGEN_DIV`).
const BUS_HZ: u32 = 12_000_000;

const CTRL: usize = 0x000;
const PWREN: usize = 0x004;
const CLKDIV: usize = 0x008;
const CLKSRC: usize = 0x00C;
const CLKENA: usize = 0x010;
const TMOUT: usize = 0x014;
const CTYPE: usize = 0x018;
const BLKSIZ: usize = 0x01C;
const BYTCNT: usize = 0x020;
const INTMASK: usize = 0x024;
const CMDARG: usize = 0x028;
const CMD: usize = 0x02C;
const RESP0: usize = 0x030;
const RINTSTS: usize = 0x044;
const STATUS: usize = 0x048;
const FIFOTH: usize = 0x04C;
const VERID: usize = 0x06C;
const HCON: usize = 0x070;
/// The data FIFO, 32 bits wide on the RK3566 (`HCON` bits 9:7 = 1).
const FIFO: usize = 0x200;

const CTRL_RESET: u32 = 1 << 0;
const CTRL_FIFO_RESET: u32 = 1 << 1;
const CTRL_DMA_RESET: u32 = 1 << 2;

const CMD_START: u32 = 1 << 31;
const CMD_USE_HOLD_REG: u32 = 1 << 29;
const CMD_UPD_CLK: u32 = 1 << 21;
const CMD_INIT: u32 = 1 << 15;
const CMD_PRV_DAT_WAIT: u32 = 1 << 13;
const CMD_DAT_WR: u32 = 1 << 10;
const CMD_DAT_EXP: u32 = 1 << 9;
const CMD_RESP_CRC: u32 = 1 << 8;
const CMD_RESP_LONG: u32 = 1 << 7;
const CMD_RESP_EXP: u32 = 1 << 6;

const INT_RESP_ERR: u32 = 1 << 1;
const INT_CMD_DONE: u32 = 1 << 2;
const INT_DATA_OVER: u32 = 1 << 3;
const INT_TXDR: u32 = 1 << 4;
const INT_RXDR: u32 = 1 << 5;
const INT_DCRC: u32 = 1 << 7;
const INT_DRTO: u32 = 1 << 9;
const INT_HTO: u32 = 1 << 10;
const INT_FRUN: u32 = 1 << 11;
const INT_SBE: u32 = 1 << 13;
const INT_EBE: u32 = 1 << 15;
const INT_DATA_ERRORS: u32 = INT_DCRC | INT_DRTO | INT_HTO | INT_FRUN | INT_SBE | INT_EBE;
const INT_RCRC: u32 = 1 << 6;
const INT_RTO: u32 = 1 << 8;
const INT_HLE: u32 = 1 << 12;

const STATUS_FIFO_FULL: u32 = 1 << 3;
const STATUS_DATA_BUSY: u32 = 1 << 9;

/// Words in the FIFO, from `STATUS`.
fn fifo_count(status: u32) -> usize {
    ((status >> 17) & 0x1FFF) as usize
}

/// How long the controller may take to take a command or finish a reset.
const TIMEOUT_US: u64 = 100_000;
/// How long a card may hold the data line busy after an R1b response.
const BUSY_TIMEOUT_US: u64 = 1_000_000;
/// How long a data transfer may take.
const DATA_TIMEOUT_US: u64 = 1_000_000;

/// What can go wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The controller did not take the command, or did not finish a reset.
    Controller,
    /// The card did not answer.
    ResponseTimeout,
    /// The card's answer failed its CRC check.
    ResponseCrc,
    /// The controller found the answer malformed.
    ResponseError,
    /// The card held the data line busy too long.
    Busy,
    /// Data failed its CRC check.
    DataCrc,
    /// The data did not arrive, or did not finish, in time.
    DataTimeout,
    /// The controller reported another data error (FIFO, start or end bit).
    Data,
}

/// One SD/MMC host controller.
pub struct Host {
    base: usize,
}

impl Host {
    /// SDMMC0, the SD card slot, with its clock and pins set up. Call
    /// [`timer::init`] first: the driver times out with the counter.
    ///
    /// The card clock tops out at 12 MHz, from the 24 MHz oscillator: 6 MB/s
    /// on 4 bits. The card's supply and I/O voltage stay as the boot ROM
    /// left them, which reads the slot on every boot.
    #[must_use]
    pub fn sdmmc0() -> Self {
        cru::sdmmc_clock_24m(0);
        // As Linux at these speeds: drive at 90 degrees, sample at 0.
        cru::sdmmc_phases(0, 1, 0);
        grf::sdmmc0();
        Self { base: SDMMC0_BASE }
    }

    /// SDMMC1, with its clock and pins set up. Call [`timer::init`] first:
    /// the driver times out with the counter.
    #[must_use]
    pub fn sdmmc1() -> Self {
        cru::sdmmc_clock_24m(1);
        // As Linux at these speeds: drive at 90 degrees (180 at reset),
        // sample at 0.
        cru::sdmmc_phases(1, 1, 0);
        grf::sdmmc1();
        Self { base: SDMMC1_BASE }
    }

    /// The controller's version register, `0x5342270a` on the RK3566.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.read(VERID)
    }

    /// The controller's hardware configuration register.
    #[must_use]
    pub fn hardware_config(&self) -> u32 {
        self.read(HCON)
    }

    /// The raw interrupt status (`RINTSTS`), for diagnosing a failed
    /// transfer: errors stay set until the next command.
    #[must_use]
    pub fn interrupt_status(&self) -> u32 {
        self.read(RINTSTS)
    }

    /// Resets the controller and starts the card clock at 400 kHz, the
    /// identification rate, on a 1-bit bus.
    ///
    /// # Errors
    ///
    /// [`Error::Controller`] if the reset does not finish.
    pub fn init(&mut self) -> Result<(), Error> {
        let resets = CTRL_RESET | CTRL_FIFO_RESET | CTRL_DMA_RESET;
        self.write(CTRL, resets);
        self.wait(TIMEOUT_US, |h| h.read(CTRL) & resets == 0)
            .ok_or(Error::Controller)?;
        self.write(PWREN, 1);
        // Polled: no interrupts, all status cleared.
        self.write(INTMASK, 0);
        self.write(RINTSTS, u32::MAX);
        // Longest data timeout; a response timeout of 0x40 card clocks (the
        // specifications allow 64).
        self.write(TMOUT, 0xFFFF_FF40);
        // Half of the 256-word FIFO as both watermarks.
        self.write(FIFOTH, (2 << 28) | (127 << 16) | 128);
        self.write(CTYPE, 0);
        self.set_clock(400_000)?;
        Ok(())
    }

    /// Sets the card clock to at most `hz`, and returns the rate it runs at.
    ///
    /// # Errors
    ///
    /// [`Error::Controller`] if the controller does not take the change.
    pub fn set_clock(&mut self, hz: u32) -> Result<u32, Error> {
        // The card clock is BUS_HZ / (2 * CLKDIV), or BUS_HZ when CLKDIV is 0.
        let div = if hz >= BUS_HZ {
            0
        } else {
            BUS_HZ.div_ceil(2 * hz)
        };
        self.write(CLKENA, 0);
        self.update_clock()?;
        self.write(CLKDIV, div);
        self.write(CLKSRC, 0);
        self.update_clock()?;
        self.write(CLKENA, 1);
        self.update_clock()?;
        Ok(if div == 0 { BUS_HZ } else { BUS_HZ / (2 * div) })
    }

    /// Sets the data bus to 4 lines, or back to 1. The card must be told
    /// first (for SDIO, CCCR `BUS_CONTROL`).
    pub fn set_bus_width_4(&mut self, four: bool) {
        self.write(CTYPE, u32::from(four));
    }

    /// Sends 80 clocks to wake the card, then CMD0 or whatever `index` is,
    /// as the first command after power-on must be.
    ///
    /// # Errors
    ///
    /// As [`Host::command`].
    pub fn first_command(&mut self, index: u8, arg: u32) -> Result<[u32; 4], Error> {
        self.send(index, arg, Response::None, CMD_INIT)
    }

    /// Sends command `index` with `arg` and returns the response: word 0 for
    /// a short one, words 0-3 (least significant first) for a long one.
    ///
    /// # Errors
    ///
    /// [`Error::ResponseTimeout`] if the card does not answer, and the other
    /// [`Error`]s as they say.
    pub fn command(&mut self, index: u8, arg: u32, response: Response) -> Result<[u32; 4], Error> {
        self.send(index, arg, response, 0)
    }

    /// Sends command `index` with `arg`, expecting `response`, and moves
    /// `data` in blocks of `block_size` bytes; the data's length must be a
    /// whole number of blocks. Returns the response, as [`Host::command`].
    ///
    /// # Errors
    ///
    /// The errors of [`Host::command`], and [`Error::DataCrc`],
    /// [`Error::DataTimeout`] and [`Error::Data`] for the data.
    ///
    /// # Panics
    ///
    /// If the data is empty or not a whole number of blocks.
    pub fn data_command(
        &mut self,
        index: u8,
        arg: u32,
        response: Response,
        data: Data<'_>,
        block_size: u16,
    ) -> Result<[u32; 4], Error> {
        let len = match &data {
            Data::Read(buf) => buf.len(),
            Data::Write(buf) => buf.len(),
        };
        assert!(
            len > 0 && block_size > 0 && len.is_multiple_of(usize::from(block_size)),
            "data must be a whole number of blocks"
        );
        self.write(CTRL, self.read(CTRL) | CTRL_FIFO_RESET);
        self.wait(TIMEOUT_US, |h| h.read(CTRL) & CTRL_FIFO_RESET == 0)
            .ok_or(Error::Controller)?;
        self.write(BLKSIZ, u32::from(block_size));
        self.write(BYTCNT, u32::try_from(len).map_err(|_| Error::Data)?);
        let extra = match data {
            Data::Read(_) => CMD_DAT_EXP,
            Data::Write(_) => CMD_DAT_EXP | CMD_DAT_WR,
        };
        let resp = self.send(index, arg, response, extra)?;
        match data {
            Data::Read(buf) => self.read_fifo(buf)?,
            Data::Write(buf) => self.write_fifo(buf)?,
        }
        Ok(resp)
    }

    /// Drains the FIFO into `buf` until the controller reports the data over.
    fn read_fifo(&mut self, buf: &mut [u8]) -> Result<(), Error> {
        let end = timer::now_us() + DATA_TIMEOUT_US;
        let mut pos = 0;
        loop {
            let status = self.read(RINTSTS);
            data_error(status)?;
            // Data over means everything is in the FIFO: drain it after.
            for _ in 0..fifo_count(self.read(STATUS)) {
                let word = self.read(FIFO).to_le_bytes();
                let n = word.len().min(buf.len().saturating_sub(pos));
                buf[pos..pos + n].copy_from_slice(&word[..n]);
                pos += n;
            }
            self.write(RINTSTS, INT_RXDR);
            if status & INT_DATA_OVER != 0 {
                self.write(RINTSTS, INT_DATA_OVER);
                return if pos == buf.len() {
                    Ok(())
                } else {
                    Err(Error::Data)
                };
            }
            if timer::now_us() > end {
                return Err(Error::DataTimeout);
            }
        }
    }

    /// Fills the FIFO from `buf` and waits for the controller to report the
    /// data over.
    fn write_fifo(&mut self, buf: &[u8]) -> Result<(), Error> {
        let end = timer::now_us() + DATA_TIMEOUT_US;
        let mut sent = 0;
        loop {
            sent += self.push(&buf[sent..])?;
            if self.write_over()? {
                return if sent == buf.len() {
                    Ok(())
                } else {
                    Err(Error::Data)
                };
            }
            if timer::now_us() > end {
                return Err(Error::DataTimeout);
            }
        }
    }

    /// Starts a write: sends command `index` for `len` bytes in blocks of
    /// `block_size`, and returns its response without moving any data.
    /// [`Host::push`] then moves it, as the FIFO takes it: while the FIFO is
    /// empty the controller stops the card clock, for up to the data
    /// timeout (about 1.4 s), so the caller may feed it between other work.
    ///
    /// # Errors
    ///
    /// As [`Host::command`].
    pub fn start_write(
        &mut self,
        index: u8,
        arg: u32,
        len: usize,
        block_size: u16,
    ) -> Result<[u32; 4], Error> {
        self.write(CTRL, self.read(CTRL) | CTRL_FIFO_RESET);
        self.wait(TIMEOUT_US, |h| h.read(CTRL) & CTRL_FIFO_RESET == 0)
            .ok_or(Error::Controller)?;
        self.write(BLKSIZ, u32::from(block_size));
        self.write(BYTCNT, u32::try_from(len).map_err(|_| Error::Data)?);
        self.send(index, arg, Response::Short, CMD_DAT_EXP | CMD_DAT_WR)
    }

    /// Puts as much of `data` into the FIFO as it has room for now, a word
    /// at a time: the bytes it took.
    ///
    /// # Errors
    ///
    /// The data error the controller reports, if any.
    pub fn push(&mut self, data: &[u8]) -> Result<usize, Error> {
        data_error(self.read(RINTSTS))?;
        let mut taken = 0;
        for chunk in data.chunks(4) {
            if self.read(STATUS) & STATUS_FIFO_FULL != 0 {
                break;
            }
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write(FIFO, u32::from_le_bytes(word));
            taken += chunk.len();
        }
        self.write(RINTSTS, INT_TXDR);
        Ok(taken)
    }

    /// Whether the write's data is over: all of it sent, and the card's CRC
    /// status back.
    ///
    /// # Errors
    ///
    /// The data error the controller reports, if any.
    pub fn write_over(&mut self) -> Result<bool, Error> {
        let status = self.read(RINTSTS);
        data_error(status)?;
        if status & INT_DATA_OVER != 0 {
            self.write(RINTSTS, INT_DATA_OVER);
            return Ok(true);
        }
        Ok(false)
    }

    /// Whether the card holds data line 0 low: busy programming.
    #[must_use]
    pub fn card_busy(&self) -> bool {
        self.read(STATUS) & STATUS_DATA_BUSY != 0
    }

    fn send(
        &mut self,
        index: u8,
        arg: u32,
        response: Response,
        extra: u32,
    ) -> Result<[u32; 4], Error> {
        let flags = match response {
            Response::None => 0,
            Response::Short | Response::ShortBusy => CMD_RESP_EXP | CMD_RESP_CRC,
            Response::ShortNoCrc => CMD_RESP_EXP,
            Response::Long => CMD_RESP_EXP | CMD_RESP_LONG | CMD_RESP_CRC,
        };
        self.write(RINTSTS, u32::MAX);
        self.write(CMDARG, arg);
        self.write(
            CMD,
            CMD_START
                | CMD_USE_HOLD_REG
                | CMD_PRV_DAT_WAIT
                | extra
                | flags
                | u32::from(index & 0x3F),
        );
        self.wait(TIMEOUT_US, |h| h.read(CMD) & CMD_START == 0)
            .ok_or(Error::Controller)?;
        let status = self
            .wait(TIMEOUT_US, |h| {
                let s = h.read(RINTSTS);
                (s & INT_CMD_DONE != 0).then_some(s)
            })
            .ok_or(Error::Controller)?;
        self.write(RINTSTS, status);
        if status & INT_RTO != 0 {
            return Err(Error::ResponseTimeout);
        }
        if status & INT_RCRC != 0 && flags & CMD_RESP_CRC != 0 {
            return Err(Error::ResponseCrc);
        }
        if status & INT_RESP_ERR != 0 {
            return Err(Error::ResponseError);
        }
        let mut resp = [0; 4];
        for (i, word) in resp.iter_mut().enumerate() {
            *word = self.read(RESP0 + 4 * i);
        }
        if response == Response::ShortBusy {
            self.wait(BUSY_TIMEOUT_US, |h| h.read(STATUS) & STATUS_DATA_BUSY == 0)
                .ok_or(Error::Busy)?;
        }
        Ok(resp)
    }

    /// Has the controller take new clock settings, without a command.
    fn update_clock(&mut self) -> Result<(), Error> {
        self.write(CMDARG, 0);
        self.write(
            CMD,
            CMD_START | CMD_UPD_CLK | CMD_PRV_DAT_WAIT | CMD_USE_HOLD_REG,
        );
        self.wait(TIMEOUT_US, |h| h.read(CMD) & CMD_START == 0)
            .ok_or(Error::Controller)?;
        if self.read(RINTSTS) & INT_HLE != 0 {
            self.write(RINTSTS, INT_HLE);
            return Err(Error::Controller);
        }
        Ok(())
    }

    /// Polls `done` until it gives something or `us` microseconds pass.
    fn wait<T>(&self, us: u64, mut done: impl FnMut(&Self) -> T) -> Option<<T as Done>::Out>
    where
        T: Done,
    {
        let end = timer::now_us() + us;
        loop {
            if let Some(out) = done(self).into_option() {
                return Some(out);
            }
            if timer::now_us() > end {
                return None;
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

/// The controller half of an SD memory card driver: see [`crate::sd`].
impl sd::Bus for Host {
    type Error = Error;

    fn timed_out(error: &Error) -> bool {
        *error == Error::ResponseTimeout
    }

    fn first_command(&mut self, index: u8, arg: u32) -> Result<[u32; 4], Error> {
        Host::first_command(self, index, arg)
    }

    fn command(&mut self, index: u8, arg: u32, response: Response) -> Result<[u32; 4], Error> {
        Host::command(self, index, arg, response)
    }

    fn data_command(
        &mut self,
        index: u8,
        arg: u32,
        response: Response,
        data: Data<'_>,
        block_size: u16,
    ) -> Result<[u32; 4], Error> {
        Host::data_command(self, index, arg, response, data, block_size)
    }

    fn start_write(
        &mut self,
        index: u8,
        arg: u32,
        len: usize,
        block_size: u16,
    ) -> Result<[u32; 4], Error> {
        Host::start_write(self, index, arg, len, block_size)
    }

    fn push(&mut self, data: &[u8]) -> Result<usize, Error> {
        Host::push(self, data)
    }

    fn write_over(&mut self) -> Result<bool, Error> {
        Host::write_over(self)
    }

    fn card_busy(&mut self) -> bool {
        Host::card_busy(self)
    }

    fn set_clock(&mut self, hz: u32) -> Result<u32, Error> {
        Host::set_clock(self, hz)
    }

    fn set_bus_width_4(&mut self, four: bool) {
        Host::set_bus_width_4(self, four);
    }

    fn now_us(&self) -> u64 {
        timer::now_us()
    }

    fn delay_us(&mut self, us: u64) {
        timer::delay_us(us);
    }
}

/// The data error `RINTSTS` reports, if any.
fn data_error(status: u32) -> Result<(), Error> {
    match status & INT_DATA_ERRORS {
        0 => Ok(()),
        e if e & INT_DCRC != 0 => Err(Error::DataCrc),
        e if e & INT_DRTO != 0 => Err(Error::DataTimeout),
        _ => Err(Error::Data),
    }
}

/// What a [`Host::wait`] condition returns: `true` or `Some(value)` when done.
trait Done {
    type Out;
    fn into_option(self) -> Option<Self::Out>;
}

impl Done for bool {
    type Out = ();
    fn into_option(self) -> Option<()> {
        self.then_some(())
    }
}

impl<T> Done for Option<T> {
    type Out = T;
    fn into_option(self) -> Option<T> {
        self
    }
}
