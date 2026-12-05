//! Time from the Arm generic timer, which counts at 24 MHz on the RK3566.
//!
//! On Rockchip the counter behind `CNTPCT_EL0` is driven by the secure timer
//! block (STIMER), which firmware must start; U-Boot's SPL does it in
//! `rockchip_stimer_init`. A program that `rockchip-run` starts is that
//! firmware, so [`init`] does it, and records the frequency in `CNTFRQ_EL0`.

use core::arch::asm;

use crate::mmio;

/// The system counter's frequency: the 24 MHz oscillator.
pub const COUNTER_HZ: u64 = 24_000_000;

/// The STIMER channel that feeds the system counter, as U-Boot's
/// `CONFIG_ROCKCHIP_STIMER_BASE` for the RK3568.
const STIMER_BASE: usize = 0xFDD1_C020;
const STIMER_LOAD_LOW: usize = STIMER_BASE;
const STIMER_LOAD_HIGH: usize = STIMER_BASE + 0x04;
const STIMER_CONTROL: usize = STIMER_BASE + 0x10;
/// `CONTROL`: counting, in free-running mode (bit 1 clear).
const STIMER_ENABLE: u32 = 1;

/// Starts the system counter if the boot ROM has not, and records its
/// frequency in `CNTFRQ_EL0`. Call once, at EL3, before anything reads the
/// counter or its frequency.
#[allow(unsafe_code)]
pub fn init() {
    if mmio::read(STIMER_CONTROL) & STIMER_ENABLE == 0 {
        mmio::write(STIMER_CONTROL, 0);
        mmio::write(STIMER_LOAD_LOW, 0xFFFF_FFFF);
        mmio::write(STIMER_LOAD_HIGH, 0xFFFF_FFFF);
        mmio::write(STIMER_CONTROL, STIMER_ENABLE);
    }
    // SAFETY: writes only the frequency register, which changes nothing but
    // what later reads of it return; the program runs at EL3, where it is
    // writable.
    unsafe { asm!("msr cntfrq_el0, {}", in(reg) COUNTER_HZ, options(nomem, nostack)) };
}

/// The counter's value: ticks of [`COUNTER_HZ`] since [`init`] or power-on.
#[must_use]
#[allow(unsafe_code)]
pub fn ticks() -> u64 {
    let value: u64;
    // SAFETY: reads a system register, with an `isb` so the read is not
    // taken early.
    unsafe {
        asm!("isb", "mrs {}, cntpct_el0", out(reg) value, options(nomem, nostack));
    }
    value
}

/// Microseconds on the counter.
#[must_use]
pub fn now_us() -> u64 {
    ticks() / (COUNTER_HZ / 1_000_000)
}

/// Delays with the counter; `embedded-hal`'s `DelayNs` will come with it.
pub fn delay_us(us: u64) {
    let end = ticks() + us * (COUNTER_HZ / 1_000_000);
    while ticks() < end {}
}

/// The exception level the core runs at.
#[must_use]
#[allow(unsafe_code)]
pub fn current_el() -> u8 {
    let value: u64;
    // SAFETY: reads a system register.
    unsafe { asm!("mrs {}, currentel", out(reg) value, options(nomem, nostack)) };
    // CurrentEL keeps the level in bits 3:2.
    ((value >> 2) & 0b11) as u8
}
