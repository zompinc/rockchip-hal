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

use crate::i2c::{Error, I2c};

/// Its I2C address.
pub const ADDRESS: u8 = 0x22;

/// `Device ID`: version and revision.
const DEVICE_ID: u8 = 0x01;
/// `Switches0`: the CC pins' pull-ups, pull-downs and measurement.
const SWITCHES0: u8 = 0x02;
/// `Power`: which blocks are on.
const POWER: u8 = 0x0B;

/// `Switches0`: the pull-up current sources on CC2 and CC1.
const PU_EN2: u8 = 1 << 7;
const PU_EN1: u8 = 1 << 6;
/// `Power`: the bandgap, the receivers and current references, and the
/// measure block.
const POWER_ON: u8 = 0b0111;

/// Makes the port a source, as a host's port is: Rp on both CC pins, at the
/// default USB current, which is the controller's own default. Returns its
/// device ID.
///
/// # Errors
///
/// The I2C error when the controller does not answer.
pub fn source(i2c: &mut I2c) -> Result<u8, Error> {
    // The first transfer on I2C3 after it is set up sometimes times out,
    // and the ones after it work.
    let id = i2c
        .read_reg(ADDRESS, DEVICE_ID)
        .or_else(|_| i2c.read_reg(ADDRESS, DEVICE_ID))?;
    i2c.write_reg(ADDRESS, POWER, POWER_ON)?;
    i2c.write_reg(ADDRESS, SWITCHES0, PU_EN2 | PU_EN1)?;
    Ok(id)
}
