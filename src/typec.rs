//! The ZERO 3W's USB-C controller: an ET7301B, which works as Fairchild's
//! FUSB302, at `0x22` on I2C3 ([`crate::i2c::I2c::i2c3`]). It drives the CC
//! pins of the host port (J9 in the schematic), whose data lines are the
//! `usbhost` controller's ([`crate::usb_host`]).
//!
//! It powers up with its pull-downs (Rd) on both CC pins, so the port says
//! it is a device: a phone, which can be either, then makes itself the host,
//! and a hub's upstream port waits for a host that never comes. [`source`]
//! puts its pull-ups (Rp) on instead, so the port says it is a host, as it
//! is. VBUS needs nothing: the port's load switch is always on. Registers
//! from the FUSB302's datasheet.

use crate::{
    i2c::{Error, I2c},
    timer,
};

/// Its I2C address.
pub const ADDRESS: u8 = 0x22;

/// `Device ID`: version and revision.
const DEVICE_ID: u8 = 0x01;
/// `Switches0`: the CC pins' pull-ups, pull-downs and measurement.
const SWITCHES0: u8 = 0x02;
/// `Control0`: bits 3:2 (`HOST_CUR`) the current the pull-ups advertise.
const CONTROL0: u8 = 0x06;
/// `Power`: which blocks are on.
const POWER: u8 = 0x0B;

/// `Switches0`: the pull-up current sources on CC2 and CC1.
const PU_EN2: u8 = 1 << 7;
const PU_EN1: u8 = 1 << 6;
/// `Control0` advertising 1.5 A, the other bits at their defaults
/// (interrupts masked). The ET7301B's pull-up currents are lower than the
/// FUSB302's: into a 5.1 k Rd, `HOST_CUR` 01 gives 0.42 V (default USB), 10
/// (the FUSB302's 1.5 A) only 0.59 V, still default to a sink, and 11 (the
/// FUSB302's 3 A) 0.92 V, the 1.5 A level (`dram-typec-probe`, 2026-12-14).
const CONTROL0_1A5: u8 = 0x2C;
/// `Power`: the bandgap, the receivers and current references, and the
/// measure block.
const POWER_ON: u8 = 0b0111;

/// How long [`source`] leaves the CC pins open first, so that whatever is
/// plugged in chooses its role again: the T90, left the source by an
/// earlier attach, turns sink. VBUS stays on, so a sink need not take it as
/// an unplug, and the T90 stays in accessory mode across it.
const DETACH_US: u64 = 1_000_000;

/// Makes the port a source, as a host's port is: Rp on both CC pins, after
/// a moment with neither, which a device takes as an unplug. The pull-ups
/// advertise 1.5 A: with the default USB current, the T90 (a Unisoc
/// tablet) makes itself the source and host on this port, whose VBUS is
/// already on when it attaches, though it is a sink and device on a PC.
/// Sets up I2C3 itself ([`I2c::i2c3`]). Returns the device ID.
///
/// # Errors
///
/// The I2C error when the controller does not answer.
pub fn source() -> Result<u8, Error> {
    let mut i2c = I2c::i2c3();
    let id = i2c.read_reg(ADDRESS, DEVICE_ID)?;
    i2c.write_reg(ADDRESS, POWER, POWER_ON)?;
    // The controller keeps its registers while the board has power: if an
    // earlier run left it a 1.5 A source, the device chose its role then.
    if i2c.read_reg(ADDRESS, SWITCHES0)? == PU_EN2 | PU_EN1
        && i2c.read_reg(ADDRESS, CONTROL0)? == CONTROL0_1A5
    {
        return Ok(id);
    }
    i2c.write_reg(ADDRESS, CONTROL0, CONTROL0_1A5)?;
    open_then_source(&mut i2c)?;
    Ok(id)
}

/// Leaves the CC pins open for [`DETACH_US`], then puts the 1.5 A pull-ups
/// back: a device takes it as an unplug and a new attach, and chooses its
/// role again. For a device that came up as the host or stalled anyway.
///
/// # Errors
///
/// The I2C error when the controller does not answer.
pub fn detach() -> Result<(), Error> {
    let mut i2c = I2c::i2c3();
    i2c.write_reg(ADDRESS, POWER, POWER_ON)?;
    i2c.write_reg(ADDRESS, CONTROL0, CONTROL0_1A5)?;
    open_then_source(&mut i2c)
}

fn open_then_source(i2c: &mut I2c) -> Result<(), Error> {
    i2c.write_reg(ADDRESS, SWITCHES0, 0)?;
    timer::delay_us(DETACH_US);
    i2c.write_reg(ADDRESS, SWITCHES0, PU_EN2 | PU_EN1)
}
