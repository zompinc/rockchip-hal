//! The resident loader: a program that stays at the top of DRAM, takes the
//! next program over USB, runs it, and gets the processor back when it ends,
//! so the boot ROM (whose USB device hangs after a reset, see
//! `docs/bench.md`) is needed only once per power-up.
//!
//! Getting the processor back is a reset of core 0 alone that starts it in
//! the loader instead of the boot ROM. Bits 12:11 of `PMU_SGRF_SOC_CON1`
//! choose what a core starts in after a reset: `00` the boot ROM, `01` the
//! PMU SRAM, `10` the system SRAM (from upstream TF-A's RK3568 port, which
//! restarts BL31 this way). [`install`] writes a trampoline to the start of
//! the PMU SRAM and sets `01`; [`exit`] resets core 0 through `RMR_EL3`. A
//! reset of the whole chip (`cru::reset`, a watchdog) clears the setting and
//! goes back to the boot ROM.
//!
//! The protocol it speaks over USB is ab-boot's `ab-boot-loader`
//! (re-exported as `slots::ab_boot_loader`), which the other HALs' loaders
//! speak too; `rockchip-run` is the other end. This module has what is the
//! RK3566's: where the loader lives, the memory it lets the PC write
//! ([`AREAS`]), the board's ID, and how a program gets back to it.

use crate::mmio;

/// Where the loader lives: the top 16 MiB of the 1 GiB of DRAM. Programs keep
/// below it.
pub const BASE: usize = 0x3F00_0000;
/// The end of DRAM, and of the loader's stack.
pub const END: usize = 0x4000_0000;

/// The PMU's secure GRF: `SOC_CON1` holds what a core starts in.
const PMU_SGRF_SOC_CON1: usize = 0xfdc0_0004;
/// Start in the PMU SRAM: bits 12:11 = `01`, with their write mask.
const REMAP_PMU_SRAM: u32 = 0x1800_0800;
/// The PMU SRAM.
const PMU_SRAM: usize = 0xfdcd_0000;
/// The trampoline: `ldr x1, target; br x1`, then the target.
const TRAMPOLINE: [u32; 2] = [0x5800_0041, 0xd61f_0020];

/// The board, in the protocol's `HELLO` reply: the Radxa ZERO 3W.
pub const BOARD: [u8; 4] = *b"RZ3W";

/// The memory programs may be written to and run from: DRAM below the
/// loader, and the system SRAM above the boot ROM's first page.
pub const AREAS: [(usize, usize); 2] = [(0, BASE), (0xfdcc_1000, 0xfdcd_0000)];

/// Whether `len` bytes at `address` lie in one of [`AREAS`].
#[must_use]
pub fn allowed(address: u64, len: u64) -> bool {
    AREAS.iter().any(|&(start, end)| {
        address >= start as u64 && address.checked_add(len).is_some_and(|e| e <= end as u64)
    })
}

/// Makes a reset of core 0 start at `entry` (the loader's `_start`), which
/// must set its own stack: writes the trampoline to the PMU SRAM and sets
/// the remap.
pub fn install(entry: usize) {
    for (i, word) in TRAMPOLINE.iter().enumerate() {
        mmio::write(PMU_SRAM + i * 4, *word);
    }
    let entry = entry as u64;
    #[expect(clippy::cast_possible_truncation, reason = "halves of a u64")]
    {
        mmio::write(PMU_SRAM + 8, entry as u32);
        mmio::write(PMU_SRAM + 12, (entry >> 32) as u32);
    }
    mmio::write(PMU_SGRF_SOC_CON1, REMAP_PMU_SRAM);
}

/// Where the PMU SRAM keeps [`SLOT_BOOT`] across a core reset, past the
/// trampoline.
const SLOT_FLAG: usize = PMU_SRAM + 0x10;
/// The flag's value while a program booted from a slot runs.
const SLOT_BOOT: u32 = u32::from_le_bytes(*b"SLOT");

/// Records whether the program about to run was booted from a slot, so the
/// loader, when it comes back, knows whether a PC is driving it.
pub fn set_slot_boot(slot: bool) {
    mmio::write(SLOT_FLAG, if slot { SLOT_BOOT } else { 0 });
}

/// Whether the program that ran last was booted from a slot.
#[must_use]
pub fn slot_boot() -> bool {
    mmio::read(SLOT_FLAG) == SLOT_BOOT
}

/// Whether a loader is installed: the remap points at the PMU SRAM, and the
/// trampoline is there.
#[must_use]
pub fn installed() -> bool {
    mmio::read(PMU_SGRF_SOC_CON1) >> 11 & 3 == 1
        && mmio::read(PMU_SRAM) == TRAMPOLINE[0]
        && mmio::read(PMU_SRAM + 4) == TRAMPOLINE[1]
}

/// Goes back to the loader if one is installed, by resetting core 0; else
/// waits forever. For a program's end and its panic handler.
pub fn exit() -> ! {
    if installed() {
        reset_core();
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Resets core 0 through `RMR_EL3`: a warm reset, back into `AArch64`.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
fn reset_core() -> ! {
    // SAFETY: asks for the core's reset; nothing runs after it.
    unsafe {
        core::arch::asm!(
            "dsb sy",
            "msr rmr_el3, {rmr}",
            "isb",
            "2: wfi",
            "b 2b",
            rmr = in(reg) 0b11u64,
            options(noreturn, nostack),
        );
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn reset_core() -> ! {
    unreachable!("only the board resets its core")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas() {
        assert!(allowed(0, 0x10_0000));
        assert!(!allowed(BASE as u64 - 4, 8));
        assert!(allowed(0xfdcc_1000, 0x1000));
        assert!(!allowed(0xfdcc_0000, 0x10));
        assert!(!allowed(u64::MAX, 2));
    }

    #[test]
    fn trampoline_loads_the_word_after_it() {
        // `ldr x1, #8`: imm19 = 2 words, Rt = 1.
        assert_eq!(TRAMPOLINE[0], 0x5800_0000 | (2 << 5) | 1);
    }
}
