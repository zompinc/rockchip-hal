//! GPIO pins as outputs and inputs, polled.
//!
//! The RK3566 has five banks of 32 pins, `GPIO0` (in the always-on PMU
//! domain) to `GPIO4`. Pin `GPIO2_A3` is bank 2, pin 3; `B0` is pin 8, `C0`
//! pin 16, `D0` pin 24. The pin must be set to its GPIO function first (see
//! [`crate::grf`]). Register layout from Linux's `gpio-rockchip.c` (v2).

use crate::mmio;

const BANK_BASE: [usize; 5] = [
    0xFDD6_0000,
    0xFE74_0000,
    0xFE75_0000,
    0xFE76_0000,
    0xFE77_0000,
];

/// `SWPORT_DR_L`: output levels of pins 0-15; `_H`, 4 bytes on, pins 16-31.
const DR: usize = 0x00;
/// `SWPORT_DDR_L`: directions, 1 for output; `_H` as for `DR`.
const DDR: usize = 0x08;
/// `EXT_PORT`: the levels on all 32 pins.
const EXT_PORT: usize = 0x70;

/// One GPIO pin.
#[derive(Clone, Copy, Debug)]
pub struct Pin {
    base: usize,
    pin: u8,
}

impl Pin {
    /// Pin `pin` (0-31) of bank `bank` (0-4).
    ///
    /// # Panics
    ///
    /// If the bank or pin does not exist.
    #[must_use]
    pub const fn new(bank: u8, pin: u8) -> Self {
        assert!(bank < 5 && pin < 32, "no such GPIO pin");
        Self {
            base: BANK_BASE[bank as usize],
            pin,
        }
    }

    /// Drives the pin, high or low.
    pub fn set_output(self, high: bool) {
        self.write(DR, high);
        self.write(DDR, true);
    }

    /// Makes the pin an input.
    pub fn set_input(self) {
        self.write(DDR, false);
    }

    /// The level on the pin.
    #[must_use]
    pub fn is_high(self) -> bool {
        mmio::read(self.base + EXT_PORT) & (1 << self.pin) != 0
    }

    /// Sets this pin's bit in a register pair with write masks.
    fn write(self, reg: usize, set: bool) {
        let addr = self.base + reg + usize::from(self.pin / 16) * 4;
        let bit = 1u16 << (self.pin % 16);
        mmio::write_masked(addr, bit, if set { bit } else { 0 });
    }
}
