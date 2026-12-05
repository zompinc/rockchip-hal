//! Volatile access to 32-bit peripheral registers.

use core::ptr;

#[inline]
#[allow(unsafe_code)]
pub(crate) fn read(addr: usize) -> u32 {
    // SAFETY: callers pass addresses of RK3566 peripheral registers, which
    // are always mapped (the MMU is off) and 4-byte aligned.
    unsafe { ptr::read_volatile(addr as *const u32) }
}

#[inline]
#[allow(unsafe_code)]
pub(crate) fn write(addr: usize, value: u32) {
    // SAFETY: as for `read`.
    unsafe { ptr::write_volatile(addr as *mut u32, value) }
}

/// Writes `value` to the bits in `mask` (within the low 16) of a Rockchip
/// register with a write mask: the high half says which low bits the write
/// changes, so no read is needed and other bits are left alone.
#[inline]
pub(crate) fn write_masked(addr: usize, mask: u16, value: u16) {
    write(addr, (u32::from(mask) << 16) | u32::from(value & mask));
}
