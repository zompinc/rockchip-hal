//! The Synopsys `DesignWare` SD/MMC host controllers ("dw-mshc"), polled.
//!
//! The RK3566 has three: SDMMC0 (the SD card slot), SDMMC1 (the Wi-Fi
//! module's SDIO bus on the ZERO 3W) and SDMMC2. This driver sends commands
//! and reads their responses; data transfers come with the SDIO driver's
//! block reads. Register map from Linux's `dw_mmc.h`.

use crate::{cru, grf, mmio, timer};

/// Base address of SDMMC1.
pub const SDMMC1_BASE: usize = 0xFE2C_0000;

/// The controller's clock: [`cru::sdmmc1_clock_24m`]'s 24 MHz, halved inside
/// the controller on Rockchip (Linux's `RK3288_CLKGEN_DIV`).
const BUS_HZ: u32 = 12_000_000;

const CTRL: usize = 0x000;
const PWREN: usize = 0x004;
const CLKDIV: usize = 0x008;
const CLKSRC: usize = 0x00C;
const CLKENA: usize = 0x010;
const TMOUT: usize = 0x014;
const CTYPE: usize = 0x018;
const INTMASK: usize = 0x024;
const CMDARG: usize = 0x028;
const CMD: usize = 0x02C;
const RESP0: usize = 0x030;
const RINTSTS: usize = 0x044;
const STATUS: usize = 0x048;
const FIFOTH: usize = 0x04C;
const VERID: usize = 0x06C;
const HCON: usize = 0x070;

const CTRL_RESET: u32 = 1 << 0;
const CTRL_FIFO_RESET: u32 = 1 << 1;
const CTRL_DMA_RESET: u32 = 1 << 2;

const CMD_START: u32 = 1 << 31;
const CMD_USE_HOLD_REG: u32 = 1 << 29;
const CMD_UPD_CLK: u32 = 1 << 21;
const CMD_INIT: u32 = 1 << 15;
const CMD_PRV_DAT_WAIT: u32 = 1 << 13;
const CMD_RESP_CRC: u32 = 1 << 8;
const CMD_RESP_LONG: u32 = 1 << 7;
const CMD_RESP_EXP: u32 = 1 << 6;

const INT_RESP_ERR: u32 = 1 << 1;
const INT_CMD_DONE: u32 = 1 << 2;
const INT_RCRC: u32 = 1 << 6;
const INT_RTO: u32 = 1 << 8;
const INT_HLE: u32 = 1 << 12;

const STATUS_DATA_BUSY: u32 = 1 << 9;

/// How long the controller may take to take a command or finish a reset.
const TIMEOUT_US: u64 = 100_000;
/// How long a card may hold the data line busy after an R1b response.
const BUSY_TIMEOUT_US: u64 = 1_000_000;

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
}

/// The response a command expects, as the SD specifications name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Response {
    /// No response (CMD0).
    None,
    /// 48 bits with a CRC: R1, R5, R6, R7.
    Short,
    /// R1 followed by a busy signal on data line 0 (CMD7).
    ShortBusy,
    /// 48 bits without a valid CRC: R3, R4 (CMD5).
    ShortNoCrc,
    /// 136 bits: R2.
    Long,
}

/// One SD/MMC host controller.
pub struct Host {
    base: usize,
}

impl Host {
    /// SDMMC1, with its clock and pins set up. Call [`timer::init`] first:
    /// the driver times out with the counter.
    #[must_use]
    pub fn sdmmc1() -> Self {
        cru::sdmmc1_clock_24m();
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
        self.set_clock(400_000)
    }

    /// Sets the card clock to at most `hz`.
    ///
    /// # Errors
    ///
    /// [`Error::Controller`] if the controller does not take the change.
    pub fn set_clock(&mut self, hz: u32) -> Result<(), Error> {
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
        self.update_clock()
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
