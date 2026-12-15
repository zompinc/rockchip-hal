//! Program slots on the SD card, through ab-boot: where they are, the card as
//! ab-boot's block device, and what a program booted from a slot does.
//!
//! The resident loader is the boot-select: at power-up, with no PC talking
//! to it, it boots the slot the boot log names (`docs/loader.md`). The
//! program it starts finds its slot with [`booted_from`], and calls
//! [`confirm`] once it works; until then it is on trial, and the board goes
//! back to the old slot if it never confirms.
//!
//! The card's first 80 MiB:
//!
//! | Bytes          | Contents                                         |
//! | -------------- | ------------------------------------------------ |
//! | 0 - 32 KiB     | the partition table, if any                      |
//! | 32 KiB - 8 MiB | the boot ROM's idblock: DDR blob, loader         |
//! | 8 MiB, 12 MiB  | the boot log's two blocks, 4 MiB apart           |
//! | 16 - 48 MiB    | slot A                                           |
//! | 48 - 80 MiB    | slot B                                           |
//!
//! A file system for recordings can start at 80 MiB.

pub use ab_boot;
pub use ab_boot_loader;

use crate::{
    dram,
    sd::{self, Block, Card},
    sdmmc::{self, Host},
};
use ab_boot::{
    Layout, LogArea,
    log::{BlockStore, BootLog},
    storage::{BLOCK, BlockDevice},
};

const MIB: u32 = 1 << 20;

/// Where the slots and the boot log are on the card. `rockchip-run` keeps a
/// copy (`tools/rockchip-run/src/slots.rs`), as of [`IDBLOCK`] and
/// [`STAGING`].
pub const LAYOUT: Layout = Layout {
    slots: [16 * MIB, 48 * MIB],
    slot_size: 32 * MIB,
    // Programs run from the start of DRAM; the loader is above.
    #[expect(clippy::cast_possible_truncation, reason = "below 1 GiB")]
    load_range: 0..dram::PROGRAM_END as u32,
    log: LogArea {
        at: [8 * MIB, 12 * MIB],
        size: 512,
    },
};
const _: () = assert!(LAYOUT.is_valid());

/// The first block the boot ROM's idblock may use, and the first it may not:
/// the boot log's.
pub const IDBLOCK: core::ops::Range<u32> = 64..8 * MIB / 512;

/// Where `rockchip-run` puts a slot image, or another file, in DRAM for the
/// loader or a program to take: away from where programs load.
pub const STAGING: u32 = 0x2000_0000;

/// The card's errors.
pub type Error = sd::Error<sdmmc::Error>;

/// The boot log on the card in the slot.
pub type Log = BootLog<BlockStore<Card<Host>>>;

impl<B: sd::Bus> BlockDevice for Card<B> {
    type Error = sd::Error<B::Error>;

    fn read(&mut self, first: u32, blocks: &mut [[u8; BLOCK]]) -> Result<(), Self::Error> {
        Card::read(self, u64::from(first), blocks)
    }

    fn write(&mut self, first: u32, blocks: &[[u8; BLOCK]]) -> Result<(), Self::Error> {
        Card::write(self, u64::from(first), blocks)
    }
}

// The two crates agree on a block.
const _: () = assert!(BLOCK == size_of::<Block>());

/// Brings up the card in the slot (SDMMC0). Call [`crate::timer::init`]
/// first.
///
/// # Errors
///
/// If there is no card, or it fails to come up.
pub fn card() -> Result<Card<Host>, Error> {
    let mut host = Host::sdmmc0();
    host.init()?;
    Card::new(host)
}

/// Brings up the card and reads its boot log.
///
/// # Errors
///
/// As [`card`], and if the card fails a read.
pub fn open() -> Result<Log, Error> {
    BootLog::open(BlockStore::new(card()?, LAYOUT.log))
}

/// The slot this program was booted from, if the loader booted it from one
/// (rather than `rockchip-run` sending it over USB).
#[cfg(feature = "rt")]
#[must_use]
pub fn booted_from() -> Option<ab_boot::Slot> {
    ab_boot::from_handoff(crate::rt::boot_arg())
}

/// For a program booted from a slot: it works, so the board boots this slot
/// from now on. Returns the slot, or `None` for a program not booted from
/// one, which this leaves alone.
///
/// # Errors
///
/// If the card fails.
#[cfg(feature = "rt")]
pub fn confirm() -> Result<Option<ab_boot::Slot>, Error> {
    let Some(slot) = booted_from() else {
        return Ok(None);
    };
    open()?.confirm(slot)?;
    Ok(Some(slot))
}
