//! The watchdog (`WDT_NS`, a Synopsys `DW_apb_wdt` at `0xfe600000`): resets
//! the whole chip unless the program [`feed`]s it in time. The loader starts
//! it before it boots a program from a slot, so a program that hangs is
//! reset, and a trial slot that never confirms falls back to the old one.
//!
//! Once enabled, the controller cannot be disabled; [`stop`] resets it
//! through the CRU instead. Its counter runs from the 24 MHz oscillator
//! (`tclk_wdt_ns`). For its timeout to reset the chip, [`start`] also sets
//! what TF-A's RK3568 port sets at boot. Registers from Linux's `dw_wdt.c`; clocks and resets
//! from `clk-rk3568.c` and `rk3568-cru.h`.

use crate::{cru, grf, mmio};

const BASE: usize = 0xfe60_0000;
/// Control: bit 0 enables it; bit 1 clear resets the chip at the first
/// timeout, rather than raising an interrupt first.
const CR: usize = BASE;
const CR_ENABLE: u32 = 1;
/// The timeout: 2^(16 + n) counts, n in bits 3:0, and in bits 7:4 for the
/// first.
const TORR: usize = BASE + 0x04;
/// Restart: writing [`KICK`] reloads the counter.
const CRR: usize = BASE + 0x0c;
const KICK: u32 = 0x76;

/// The counter's clock.
const HZ: u64 = 24_000_000;

/// The shortest timeout of at least `seconds`, up to 89 s: its setting.
const fn top_for(seconds: u32) -> u32 {
    let mut top = 0;
    while top < 15 && (1u64 << (16 + top)) < seconds as u64 * HZ {
        top += 1;
    }
    top
}

/// The timeout a setting gives, in milliseconds.
const fn millis(top: u32) -> u64 {
    (1u64 << (16 + top)) * 1000 / HZ
}

/// Starts the watchdog with a timeout of at least `seconds` (at most about
/// 89): the timeout it got, in milliseconds. From then on the program must
/// [`feed`] it within that, or the chip resets.
#[must_use = "the timeout says how often to feed it"]
pub fn start(seconds: u32) -> u64 {
    cru::wdt_clocks_on();
    // Neither is set without TF-A, and without them the timeout resets
    // nothing.
    cru::wdt_reset_routing();
    grf::wdt_reset_enable();
    let top = top_for(seconds);
    mmio::write(TORR, top << 4 | top);
    mmio::write(CRR, KICK);
    mmio::write(CR, CR_ENABLE);
    millis(top)
}

/// Whether the watchdog is running.
#[must_use]
pub fn running() -> bool {
    cru::wdt_clocks_are_on() && mmio::read(CR) & CR_ENABLE != 0
}

/// Restarts the watchdog's count, if it is running.
pub fn feed() {
    if running() {
        mmio::write(CRR, KICK);
    }
}

/// Stops the watchdog, by resetting it.
pub fn stop() {
    cru::wdt_reset();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeouts_round_up() {
        assert_eq!(top_for(0), 0);
        assert_eq!(top_for(10), 12);
        assert_eq!(millis(12), 11_184);
        assert_eq!(top_for(20), 13);
        assert_eq!(top_for(1000), 15, "the longest");
        assert_eq!(millis(15), 89_478);
    }
}
