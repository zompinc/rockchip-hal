//! The board's slot layout, as rockchip-hal's `src/slots.rs` defines it:
//! copied, since the library builds only for the board. Change both
//! together.

use ab_boot::{Layout, LogArea};

const MIB: u32 = 1 << 20;

/// Where the slots and the boot log are on the card.
pub const LAYOUT: Layout = Layout {
    slots: [16 * MIB, 48 * MIB],
    slot_size: 32 * MIB,
    // `dram::PROGRAM_END`: the loader and the uncached area are above.
    load_range: 0..0x3EE0_0000,
    log: LogArea {
        at: [8 * MIB, 12 * MIB],
        size: 512,
    },
};
const _: () = assert!(LAYOUT.is_valid());

/// The first block of the boot ROM's idblock.
pub const IDBLOCK_START: usize = 64;

/// Where a slot image, or a file for a program, goes in DRAM.
pub const STAGING: u64 = 0x2000_0000;
