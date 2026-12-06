//! A `critical-section` implementation for programs that run on one core:
//! masks IRQ and FIQ on the calling core and restores them afterwards. It
//! does not keep another core out.

use core::arch::asm;

struct Daif;

critical_section::set_impl!(Daif);

#[allow(unsafe_code)]
// SAFETY: acquire returns the previous mask and release puts it back, so
// nested sections restore the state they found.
unsafe impl critical_section::Impl for Daif {
    unsafe fn acquire() -> u64 {
        let daif: u64;
        // SAFETY: reads the interrupt mask and then masks IRQ and FIQ on
        // this core; touches no memory.
        unsafe {
            asm!("mrs {}, daif", "msr daifset, #3", out(reg) daif, options(nomem, nostack));
        }
        daif
    }

    unsafe fn release(daif: u64) {
        // SAFETY: restores the mask acquire read.
        unsafe {
            asm!("msr daif, {}", in(reg) daif, options(nomem, nostack));
        }
    }
}
