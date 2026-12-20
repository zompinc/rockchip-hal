//! FAT32 for recordings: sd-storage's `fat32-volume` crate, shared with the
//! other boards' HALs, with the partition where this board puts it.
//!
//! The card's first 80 MiB hold the boot ROM's idblock, the boot log and
//! the program slots ([`crate::slots`]), none of them in the partition
//! table, so the partition starts at [`PARTITION_START`].

pub use fat32::*;

/// Where the partition starts: 80 MiB, past the program slots, in blocks.
pub const PARTITION_START: u64 = 80 * 2048;

/// Writes an MBR with one FAT32 partition, from [`PARTITION_START`] to the
/// end of the card: its first block and length.
///
/// # Errors
///
/// As [`fat32::make_partition`].
pub fn make_partition<D: Disk>(
    disk: &mut D,
    signature: u32,
) -> Result<(u64, u64), Error<D::Error>> {
    fat32::make_partition(disk, PARTITION_START, signature)
}
