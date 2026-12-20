//! The MMU at EL3: an identity map with the caches on.
//!
//! With the MMU off every data access is to Device memory: uncached, and
//! without the exclusive accesses that read-modify-write atomics compile to
//! (they fault with ESR `0x96000035`). [`enable`] maps the 4 GiB address
//! space onto itself with 4 KiB granules:
//!
//! - DRAM (the ZERO 3W's 1 GiB from 0) as Normal, write-back cached memory,
//!   when the program asks for it: only once DRAM works, since the core may
//!   read Normal memory speculatively; except 2 MiB of it
//!   ([`dram::UNCACHED`]), Normal but uncached, for memory a DMA master walks;
//! - the 64 KiB system SRAM as Normal memory;
//! - everything else from `0xF000_0000` (the peripherals and the boot ROM)
//!   as Device-nGnRnE memory, never executable;
//! - nothing in between.
//!
//! No driver here uses DMA, so turning the data cache on needs no cache
//! maintenance. Descriptor layout from the Arm Architecture Reference
//! Manual (VMSAv8-64).

use core::cell::UnsafeCell;

use crate::dram;

/// The system SRAM.
const SRAM_BASE: u64 = 0xFDCC_0000;
const SRAM_SIZE: u64 = 0x1_0000;
/// Where Device memory starts.
const DEVICE_BASE: u64 = 0xF000_0000;

const GIB: u64 = 1 << 30;
const BLOCK_2M: u64 = 1 << 21;
const PAGE: u64 = 1 << 12;

/// `MAIR_EL3`: attribute 0 Device-nGnRnE, attribute 1 Normal, inner and
/// outer write-back, read- and write-allocate, attribute 2 Normal, inner and
/// outer non-cacheable.
const MAIR: u64 = (0xFF << 8) | (0x44 << 16);
const ATTR_DEVICE: u64 = 0 << 2;
const ATTR_NORMAL: u64 = 1 << 2;
const ATTR_UNCACHED: u64 = 2 << 2;

// Descriptor bits.
const VALID_BLOCK: u64 = 0b01;
const VALID_TABLE_OR_PAGE: u64 = 0b11;
/// Inner Shareable (bits 9:8 = 3), for Normal memory.
const INNER_SHAREABLE: u64 = 3 << 8;
/// The access flag: without it the first access faults.
const AF: u64 = 1 << 10;
/// Execute never.
const XN: u64 = 1 << 54;

const NORMAL: u64 = ATTR_NORMAL | INNER_SHAREABLE | AF;
const UNCACHED: u64 = ATTR_UNCACHED | INNER_SHAREABLE | AF;
const DEVICE: u64 = ATTR_DEVICE | AF | XN;

/// `TCR_EL3`: a 32-bit address space (`T0SZ` = 32, so walks start at level
/// 1), 4 KiB granules, walks cached write-back and Inner Shareable, 32-bit
/// physical addresses; bits 31 and 23 are RES1.
const TCR: u64 = 32 | (1 << 8) | (1 << 10) | (3 << 12) | (1 << 31) | (1 << 23);

/// `SCTLR_EL3`: MMU (bit 0), data cache (bit 2), instruction cache (bit
/// 12).
const SCTLR_M_C_I: u64 = (1 << 0) | (1 << 2) | (1 << 12);

/// A translation table, aligned as the walker needs.
#[repr(C, align(4096))]
struct Table(UnsafeCell<[u64; 512]>);

/// The level 1 table: four 1 GiB entries. With `T0SZ` = 32 it needs only
/// 32-byte alignment.
#[repr(C, align(32))]
struct Level1(UnsafeCell<[u64; 4]>);

// SAFETY: the tables are written only by `enable`, once, before the MMU
// reads them, on one core.
#[allow(unsafe_code)]
unsafe impl Sync for Table {}
// SAFETY: as for `Table`.
#[allow(unsafe_code)]
unsafe impl Sync for Level1 {}

static L1: Level1 = Level1(UnsafeCell::new([0; 4]));
/// Level 2 for DRAM, the first GiB: 2 MiB entries.
static L2_DRAM: Table = Table(UnsafeCell::new([0; 512]));
/// Level 2 for the last GiB: 2 MiB entries.
static L2: Table = Table(UnsafeCell::new([0; 512]));
/// Level 3 for the 2 MiB that hold the SRAM among peripherals.
static L3: Table = Table(UnsafeCell::new([0; 512]));

/// Builds the identity map and turns on the MMU and both caches. Map DRAM
/// only once it works (a program that runs from DRAM, or after
/// [`dram`] setup).
///
/// Call once, at EL3, before anything else relies on caching or atomics.
#[allow(unsafe_code)]
pub fn enable(map_dram: bool) {
    let l1 = L1.0.get();
    let l2 = L2.0.get();
    let l2_dram = L2_DRAM.0.get();
    let l3 = L3.0.get();
    let sram_block = SRAM_BASE & !(BLOCK_2M - 1);

    // SAFETY: the MMU is off and nothing else uses the tables; these are
    // plain writes to statics this module owns.
    unsafe {
        let l1 = &mut *l1;
        let l2 = &mut *l2;
        let l2_dram = &mut *l2_dram;
        let l3 = &mut *l3;
        *l1 = [0; 4];
        if map_dram {
            const _: () = assert!(dram::SIZE as u64 == GIB, "DRAM is one 1 GiB");
            const _: () = assert!(dram::UNCACHED_SIZE as u64 == BLOCK_2M);
            for (i, entry) in l2_dram.iter_mut().enumerate() {
                let addr = dram::BASE as u64 + i as u64 * BLOCK_2M;
                let attrs = if addr == dram::UNCACHED as u64 {
                    UNCACHED
                } else {
                    NORMAL
                };
                *entry = addr | attrs | VALID_BLOCK;
            }
            l1[0] = l2_dram.as_ptr() as u64 | VALID_TABLE_OR_PAGE;
        }
        l1[3] = l2.as_ptr() as u64 | VALID_TABLE_OR_PAGE;

        for (i, entry) in l2.iter_mut().enumerate() {
            let addr = 3 * GIB + i as u64 * BLOCK_2M;
            *entry = if addr == sram_block {
                l3.as_ptr() as u64 | VALID_TABLE_OR_PAGE
            } else if addr >= DEVICE_BASE {
                addr | DEVICE | VALID_BLOCK
            } else {
                0
            };
        }
        for (i, entry) in l3.iter_mut().enumerate() {
            let addr = sram_block + i as u64 * PAGE;
            let attrs = if (SRAM_BASE..SRAM_BASE + SRAM_SIZE).contains(&addr) {
                NORMAL
            } else {
                DEVICE
            };
            *entry = addr | attrs | VALID_TABLE_OR_PAGE;
        }
    }

    // SAFETY: the tables map the running code, its stack and data (SRAM, or
    // DRAM when the program runs there) to themselves, so execution
    // continues at the same addresses once translation is on. The caches
    // are invalid out of reset and were off until now, so they hold nothing
    // stale.
    unsafe {
        board_asm!(
            "msr mair_el3, {mair}",
            "msr tcr_el3, {tcr}",
            "msr ttbr0_el3, {ttbr}",
            "dsb sy",
            "tlbi alle3",
            "dsb sy",
            "isb",
            "mrs {t}, sctlr_el3",
            "orr {t}, {t}, {bits}",
            "msr sctlr_el3, {t}",
            "isb",
            mair = in(reg) MAIR,
            tcr = in(reg) TCR,
            ttbr = in(reg) l1 as u64,
            bits = in(reg) SCTLR_M_C_I,
            t = out(reg) _,
            options(nostack),
        );
    }
}

/// Cleans and invalidates `len` bytes from `start` to the point of
/// coherency, so code that runs with the caches off (or another master)
/// sees what this core wrote through them.
#[allow(unsafe_code)]
pub fn clean_to_poc(start: usize, len: usize) {
    let ctr: u64;
    // SAFETY: reads a system register.
    unsafe { board_asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    // CTR_EL0.DminLine, bits 19:16: log2 of the smallest data line in words.
    let line = 4usize << ((ctr >> 16) & 0xF);
    let mut addr = start & !(line - 1);
    while addr < start + len {
        // SAFETY: cache maintenance by address changes no memory contents.
        unsafe { board_asm!("dc civac, {}", in(reg) addr, options(nostack)) };
        addr += line;
    }
    // SAFETY: a barrier.
    unsafe { board_asm!("dsb sy", options(nostack)) };
}

/// Turns the MMU and caches off, cleans and invalidates the whole data cache
/// (so nothing cached outlives the hand-over), and jumps to `entry` at EL3
/// with `args` in `x0`-`x3` and interrupts masked, as a boot loader hands
/// over to the next stage, such as Arm Trusted Firmware's BL31.
///
/// # Safety
///
/// `entry` must be code that expects the MMU and caches off, and everything
/// it reads must have been cleaned with [`clean_to_poc`]. Nothing after the
/// MMU is off touches the stack, whose cached lines are not written back.
// Explicit registers, which rustc checks on every target: the board only.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
pub unsafe fn leave(entry: usize, args: [u64; 4]) -> ! {
    // SAFETY: the caller's contract. The code runs from DRAM or the SRAM,
    // mapped to themselves, so it continues at the same addresses once
    // translation is off; the registers hold everything it needs.
    unsafe {
        // No outputs are allowed with `noreturn`, so the scratch register
        // (x6) comes in as an input it overwrites: nothing runs after.
        board_asm!(
            "msr daifset, #0xf",
            "dsb sy",
            "mrs x6, sctlr_el3",
            "bic x6, x6, x4",
            "msr sctlr_el3, x6",
            "isb",
            // With the data cache off, clean and invalidate all of it by
            // set and way, every level to the point of coherency: lines
            // this program or an earlier one dirtied would otherwise shadow
            // what the next one writes with its caches off, its page tables
            // among them. The loop is the Arm Architecture Reference
            // Manual's: CLIDR for the levels, CCSIDR for each one's lines,
            // ways and sets.
            "mrs x7, clidr_el1",
            "ubfx x8, x7, #24, #3",
            "lsl x8, x8, #1",
            "cbz x8, 7f",
            "mov x9, #0",
            "2:",
            "add x10, x9, x9, lsr #1",
            "lsr x11, x7, x10",
            "and x11, x11, #7",
            "cmp x11, #2",
            "b.lt 6f",
            "msr csselr_el1, x9",
            "isb",
            "mrs x11, ccsidr_el1",
            "and x12, x11, #7",
            "add x12, x12, #4",
            "ubfx x13, x11, #3, #10",
            "clz w14, w13",
            "ubfx x15, x11, #13, #15",
            "3:",
            "mov x16, x13",
            "4:",
            "lsl x17, x16, x14",
            "orr x17, x17, x9",
            "lsl x6, x15, x12",
            "orr x17, x17, x6",
            "dc cisw, x17",
            "subs x16, x16, #1",
            "b.ge 4b",
            "subs x15, x15, #1",
            "b.ge 3b",
            "6:",
            "add x9, x9, #2",
            "cmp x8, x9",
            "b.gt 2b",
            "7:",
            "dsb sy",
            "ic iallu",
            "tlbi alle3",
            "dsb sy",
            "isb",
            "br x5",
            in("x0") args[0],
            in("x1") args[1],
            in("x2") args[2],
            in("x3") args[3],
            in("x4") SCTLR_M_C_I,
            in("x5") entry,
            in("x6") 0u64,
            in("x7") 0u64,
            in("x8") 0u64,
            in("x9") 0u64,
            in("x10") 0u64,
            in("x11") 0u64,
            in("x12") 0u64,
            in("x13") 0u64,
            in("x14") 0u64,
            in("x15") 0u64,
            in("x16") 0u64,
            in("x17") 0u64,
            options(noreturn, nostack),
        );
    }
}

/// Whether the MMU is on (`SCTLR_EL3.M`).
#[must_use]
#[allow(unsafe_code)]
pub fn is_enabled() -> bool {
    let sctlr: u64;
    // SAFETY: reads a system register.
    unsafe { board_asm!("mrs {}, sctlr_el3", out(reg) sctlr, options(nomem, nostack)) };
    sctlr & 1 != 0
}
