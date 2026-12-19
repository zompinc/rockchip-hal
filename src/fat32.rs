//! FAT32 for recordings: a partition after the boot area, formatting it,
//! and files that only grow, written a cluster at a time.
//!
//! The card's first 80 MiB hold the boot ROM's idblock, the boot log and
//! the program slots ([`crate::slots`]), none of them in the partition
//! table. [`partition`] finds, and [`make_partition`] writes, one FAT32
//! partition (type `0x0C`) from [`PARTITION_START`] to the end of the card,
//! which a PC mounts as an ordinary drive. [`format`] formats it as
//! Microsoft's FAT specification does, with the data area aligned to 4 MiB,
//! the erase unit of most cards.
//!
//! [`Volume`] keeps files in the root directory only, with 8.3 names, and
//! no time stamps (there is no clock): enough for one file per call. A
//! file's data goes straight to the clusters [`Volume::allocate`] hands out,
//! written by the caller in whatever way suits it; the FAT and the
//! directory entry change only in memory, and come out as block writes
//! ([`Volume::take_write`]) when the caller [`Volume::commit`]s. So nothing
//! here writes while a file grows, and a caller that must not stall can put
//! those writes in the same queue as its data. Reads are synchronous, and
//! small: a FAT block every 4 MiB of data, a directory block per file.
//!
//! Nothing here knows the RK3566; the card is behind [`Disk`].

use core::fmt;

use crate::sd::{BLOCK_SIZE, Block};

/// Where the partition starts: 80 MiB, past the program slots, in blocks.
pub const PARTITION_START: u64 = 80 * 2048;
/// Blocks in 4 MiB: what the data area is aligned to.
const ALIGN: u64 = 8192;
/// Reserved blocks before the FATs, at least: the boot sector, `FSInfo` and
/// their backups.
const MIN_RESERVED: u64 = 32;
const FATS: u32 = 2;
/// The FAT's end-of-chain mark, and what makes a FAT entry free.
const EOC: u32 = 0x0FFF_FFFF;
const FREE: u32 = 0;
const ENTRY_MASK: u32 = 0x0FFF_FFFF;
/// FAT entries in a block.
#[expect(clippy::cast_possible_truncation, reason = "128")]
const PER_BLOCK: u32 = (BLOCK_SIZE / 4) as u32;
/// Directory entries in a block.
const DIR_PER_BLOCK: usize = BLOCK_SIZE / 32;
/// The most entries the root directory grows to, as FAT32 tools expect of
/// a directory: past it, walking the root would take seconds.
const MAX_ROOT_ENTRIES: u32 = 65_536;
/// The date of every entry: 1980-01-01, as there is no clock.
const DATE: u16 = (1 << 5) | 1;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_VOLUME: u8 = 0x08;
const ATTR_LONG_NAME: u8 = 0x0F;
const ATTR_DIRECTORY: u8 = 0x10;
/// A deleted entry's first byte.
const DELETED: u8 = 0xE5;
/// The most blocks [`Volume::read`] reads at once.
const READ_BLOCKS: usize = 8;
/// Pending block writes [`Volume`] holds at most.
const QUEUE: usize = 8;

/// A device of 512-byte blocks.
pub trait Disk {
    /// What a failed transfer reports.
    type Error: Copy + fmt::Debug;

    /// Its size in blocks.
    fn blocks(&self) -> u64;

    /// Reads `buf.len()` blocks from block `start`.
    ///
    /// # Errors
    ///
    /// The device's.
    fn read(&mut self, start: u64, buf: &mut [Block]) -> Result<(), Self::Error>;

    /// Writes `buf` from block `start`, and returns once it is stored.
    ///
    /// # Errors
    ///
    /// The device's.
    fn write(&mut self, start: u64, buf: &[Block]) -> Result<(), Self::Error>;
}

impl<B: crate::sd::Bus> Disk for crate::sd::Card<B> {
    type Error = crate::sd::Error<B::Error>;

    fn blocks(&self) -> u64 {
        crate::sd::Card::blocks(self)
    }

    fn read(&mut self, start: u64, buf: &mut [Block]) -> Result<(), Self::Error> {
        crate::sd::Card::read(self, start, buf)
    }

    fn write(&mut self, start: u64, buf: &[Block]) -> Result<(), Self::Error> {
        crate::sd::Card::write(self, start, buf)
    }
}

/// What can go wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// The device failed.
    Disk(E),
    /// No FAT32 partition, or not one this module reads.
    NoFileSystem,
    /// The device is too small for a partition after the boot area.
    TooSmall,
    /// No free cluster left.
    Full,
    /// No free entry in the root directory.
    DirectoryFull,
    /// Pending writes would overflow the queue: take them first.
    QueueFull,
    /// No file at that root directory entry.
    NotFound,
    /// A file's clusters run off the volume.
    Corrupt,
}

impl<E> From<E> for Error<E> {
    fn from(e: E) -> Self {
        Self::Disk(e)
    }
}

impl<E: fmt::Debug> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disk(e) => write!(f, "disk: {e:?}"),
            Self::NoFileSystem => f.write_str("no FAT32 partition"),
            Self::TooSmall => f.write_str("the card is too small for recordings"),
            Self::Full => f.write_str("the card is full"),
            Self::DirectoryFull => f.write_str("the root directory is full"),
            Self::QueueFull => f.write_str("too many writes pending"),
            Self::NotFound => f.write_str("no such file"),
            Self::Corrupt => f.write_str("a file's clusters run off the volume"),
        }
    }
}

fn u16_at(b: &Block, at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &Block, at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// A block number as the 32 bits the on-disk structures hold.
#[expect(
    clippy::cast_possible_truncation,
    reason = "callers keep below 2 TiB, the MBR's limit"
)]
const fn lba(v: u64) -> u32 {
    v as u32
}

/// The FAT32 partition in the MBR, if there is one: its first block and
/// size in blocks.
///
/// # Errors
///
/// If the read fails.
pub fn partition<D: Disk>(disk: &mut D) -> Result<Option<(u64, u64)>, D::Error> {
    let mut mbr = [[0; BLOCK_SIZE]];
    disk.read(0, &mut mbr)?;
    let mbr = &mbr[0];
    if mbr[510..512] != [0x55, 0xAA] {
        return Ok(None);
    }
    Ok((0..4).find_map(|i| {
        let entry = 446 + 16 * i;
        let start = u64::from(u32_at(mbr, entry + 8));
        let size = u64::from(u32_at(mbr, entry + 12));
        (matches!(mbr[entry + 4], 0x0B | 0x0C) && size > 0).then_some((start, size))
    }))
}

/// Writes an MBR with one FAT32 partition, from [`PARTITION_START`] to the
/// end of the card (to a whole 4 MiB), and clears a GPT header behind it.
/// What was in the partition table is gone; the boot area is untouched.
/// `signature` is the disk's ID in the MBR, which Windows tells disks
/// apart by: not zero.
///
/// # Errors
///
/// [`Error::TooSmall`] for a device with less than 64 MiB after the boot
/// area, or the device's error.
pub fn make_partition<D: Disk>(
    disk: &mut D,
    signature: u32,
) -> Result<(u64, u64), Error<D::Error>> {
    let end = (disk.blocks().min(u64::from(u32::MAX)) / ALIGN) * ALIGN;
    if end < PARTITION_START + 16 * ALIGN {
        return Err(Error::TooSmall);
    }
    let size = end - PARTITION_START;
    let mut blocks = [[0; BLOCK_SIZE]; 2];
    let mbr = &mut blocks[0];
    let entry = 446;
    // Not bootable; CHS fields saturated, as for any partition past 8 GB.
    mbr[entry + 1..entry + 4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    mbr[entry + 4] = 0x0C;
    mbr[entry + 5..entry + 8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    put32(mbr, entry + 8, lba(PARTITION_START));
    put32(mbr, entry + 12, lba(size));
    put32(mbr, 440, signature.max(1));
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    disk.write(0, &blocks)?;
    Ok((PARTITION_START, size))
}

/// Blocks a cluster for a FAT32 volume of `blocks`, as Microsoft's table
/// gives them: 4 KiB up to 8 GB, 8 KiB to 16 GB, 16 KiB to 32 GB, then 32 KiB.
const fn cluster_blocks(blocks: u64) -> u32 {
    if blocks <= 16_777_216 {
        8
    } else if blocks <= 33_554_432 {
        16
    } else if blocks <= 67_108_864 {
        32
    } else {
        64
    }
}

/// The layout [`format`] gives `blocks` blocks from `start`: reserved
/// blocks, blocks a FAT, blocks a cluster, and clusters.
fn layout(start: u64, blocks: u64) -> (u64, u32, u32, u32) {
    let per_cluster = cluster_blocks(blocks);
    // Microsoft's FAT size, then reserved blocks enough to put the data
    // area on a 4 MiB boundary of the card.
    // Microsoft's (256 * per_cluster + FATS) / 2: blocks of data and FAT
    // that one FAT block covers.
    let covered = 128 * u64::from(per_cluster) + u64::from(FATS) / 2;
    let fat_blocks = (blocks - MIN_RESERVED).div_ceil(covered);
    let fats = u64::from(FATS) * fat_blocks;
    let data = (start + MIN_RESERVED + fats).div_ceil(ALIGN) * ALIGN;
    let reserved = data - start - fats;
    let clusters = (blocks - reserved - fats) / u64::from(per_cluster);
    #[expect(clippy::cast_possible_truncation, reason = "below 2^28 entries")]
    (
        reserved,
        fat_blocks as u32,
        per_cluster,
        clusters.min(u64::from(ENTRY_MASK - 16)) as u32,
    )
}

/// Formats `blocks` blocks from block `start` as FAT32, labelled `label`:
/// the boot sector and `FSInfo` with their backups, zeroed FATs and an
/// empty root directory. Zeroing the FATs is most of it: 15 MB for 64 GB.
/// `progress` runs between writes, for a watchdog.
///
/// # Errors
///
/// [`Error::TooSmall`] below 65525 clusters, or the device's error.
pub fn format<D: Disk>(
    disk: &mut D,
    start: u64,
    blocks: u64,
    label: [u8; 11],
    serial: u32,
    mut progress: impl FnMut(),
) -> Result<(), Error<D::Error>> {
    let (reserved, fat_blocks, per_cluster, clusters) = layout(start, blocks);
    if clusters < 65_525 {
        return Err(Error::TooSmall);
    }
    let mut boot = [0u8; BLOCK_SIZE];
    boot[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    boot[3..11].copy_from_slice(b"MSWIN4.1");
    put16(&mut boot, 11, 512);
    #[expect(clippy::cast_possible_truncation, reason = "at most 64")]
    {
        boot[13] = per_cluster as u8;
    }
    #[expect(clippy::cast_possible_truncation, reason = "below 4 MiB of blocks")]
    put16(&mut boot, 14, reserved as u16);
    #[expect(clippy::cast_possible_truncation, reason = "2")]
    {
        boot[16] = FATS as u8;
    }
    boot[21] = 0xF8;
    put16(&mut boot, 24, 63);
    put16(&mut boot, 26, 255);
    put32(&mut boot, 28, lba(start));
    put32(&mut boot, 32, lba(blocks));
    put32(&mut boot, 36, fat_blocks);
    put32(&mut boot, 44, 2); // the root directory's cluster
    put16(&mut boot, 48, 1); // FSInfo
    put16(&mut boot, 50, 6); // the backup boot sector
    boot[64] = 0x80;
    boot[66] = 0x29;
    put32(&mut boot, 67, serial);
    boot[71..82].copy_from_slice(&label);
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510] = 0x55;
    boot[511] = 0xAA;
    let mut info = [0u8; BLOCK_SIZE];
    put32(&mut info, 0, 0x4161_5252);
    put32(&mut info, 484, 0x6141_7272);
    // Free count and next free cluster unknown: a PC works them out.
    put32(&mut info, 488, u32::MAX);
    put32(&mut info, 492, u32::MAX);
    put32(&mut info, 508, 0xAA55_0000);

    // Zero the reserved area's first blocks, the FATs and the root
    // directory's cluster, then write the structures over them.
    let zeros = [[0u8; BLOCK_SIZE]; 32];
    let fat_start = start + reserved;
    let root = fat_start + u64::from(FATS) * u64::from(fat_blocks);
    for (from, len) in [
        (start, 16),
        (fat_start, u64::from(FATS) * u64::from(fat_blocks)),
        (root, u64::from(per_cluster)),
    ] {
        let mut at = from;
        while at < from + len {
            let n = (from + len - at).min(zeros.len() as u64);
            #[expect(clippy::cast_possible_truncation, reason = "at most 32")]
            disk.write(at, &zeros[..n as usize])?;
            at += n;
            progress();
        }
    }
    let mut fat = [0u8; BLOCK_SIZE];
    put32(&mut fat, 0, 0x0FFF_FFF8);
    put32(&mut fat, 4, EOC);
    put32(&mut fat, 8, EOC);
    for copy in 0..u64::from(FATS) {
        disk.write(fat_start + copy * u64::from(fat_blocks), &[fat])?;
    }
    let mut dir = [0u8; BLOCK_SIZE];
    dir[0..11].copy_from_slice(&label);
    dir[11] = ATTR_VOLUME;
    put16(&mut dir, 24, DATE);
    disk.write(root, &[dir])?;
    disk.write(start + 1, &[info])?;
    disk.write(start + 7, &[info])?;
    disk.write(start + 6, &[boot])?;
    disk.write(start, &[boot])?;
    Ok(())
}

/// A block to write, which [`Volume::take_write`] hands out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Write {
    /// Where.
    pub block: u64,
    /// What.
    pub data: Block,
}

impl fmt::Debug for Write {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Write({})", self.block)
    }
}

/// One FAT block, held while files grow.
#[derive(Clone, Copy)]
struct Cached {
    /// Its index within the FAT.
    index: u32,
    data: Block,
    dirty: bool,
}

/// A file that grows.
#[derive(Clone, Copy)]
pub struct File {
    /// Its directory entry: the block, a copy of it, and the entry's index.
    dir_block: u64,
    dir: Block,
    entry: usize,
    /// The entry's place in the root directory, as [`Entry::index`].
    index: u32,
    first: u32,
    last: u32,
}

impl File {
    /// Its first block on the card, once it has a cluster.
    #[must_use]
    pub fn first_cluster(&self) -> u32 {
        self.first
    }

    /// Its directory entry's place in the root, as [`Entry::index`] gives
    /// it when the file is listed.
    #[must_use]
    pub fn index(&self) -> u32 {
        self.index
    }
}

/// A file in the root directory, as [`Volume::file_from`] finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Its place among the root directory's entries, from 0. It names the
    /// file for as long as the file lasts: entries are never reused.
    pub index: u32,
    /// Its 8.3 name, space padded.
    pub name: [u8; 11],
    /// Its length in bytes.
    pub size: u32,
    /// Its first cluster, 0 when it has none.
    pub first: u32,
    /// When it was last written: FAT's date, then its time.
    pub modified: (u16, u16),
}

impl Entry {
    fn parse(index: u32, e: &[u8]) -> Self {
        let mut name = [0; 11];
        name.copy_from_slice(&e[..11]);
        let word = |at: usize| u16::from_le_bytes([e[at], e[at + 1]]);
        Self {
            index,
            name,
            size: u32::from_le_bytes([e[28], e[29], e[30], e[31]]),
            first: (u32::from(word(20)) << 16) | u32::from(word(26)),
            modified: (word(24), word(22)),
        }
    }
}

/// Where the last [`Volume::read`] of a file got to in its clusters, so
/// that reading on from there reads no FAT.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cursor {
    first: u32,
    /// The cluster's place in the file, and the cluster.
    index: u32,
    cluster: u32,
}

/// A count of the free clusters under way.
#[derive(Clone, Copy, Debug, Default)]
struct Count {
    /// The next FAT block to read.
    block: u32,
    /// Free clusters in the blocks read, as they are now.
    free: u32,
    /// The first of them.
    first: Option<u32>,
}

/// A mounted FAT32 volume.
pub struct Volume {
    fat_start: u64,
    fat_blocks: u32,
    data_start: u64,
    per_cluster: u32,
    /// The highest cluster number.
    max: u32,
    root: u32,
    /// Where the next free cluster is looked for.
    hint: u32,
    /// Free clusters, once [`Volume::count_free`] has counted them.
    free: Option<u32>,
    /// The count under way, until it ends.
    counting: Option<Count>,
    cache: Option<Cached>,
    /// The next free directory entry: its block, its index there, and its
    /// place in the root.
    free_entry: Option<(u64, usize, u32)>,
    /// The highest number in a name made with [`Volume::numbered`] so far.
    last_number: u32,
    queue: [Option<Write>; QUEUE],
}

impl Volume {
    /// Mounts the FAT32 volume at block `start`, and scans the root
    /// directory for a free entry and the highest numbered name with
    /// `prefix` (as [`Volume::numbered`] makes them).
    ///
    /// # Errors
    ///
    /// [`Error::NoFileSystem`] if the boot sector is not FAT32's, or the
    /// device's error.
    pub fn open<D: Disk>(
        disk: &mut D,
        start: u64,
        prefix: &[u8; 4],
    ) -> Result<Self, Error<D::Error>> {
        let mut b = [[0; BLOCK_SIZE]];
        disk.read(start, &mut b)?;
        let boot = &b[0];
        let fat_blocks = u32_at(boot, 36);
        let per_cluster = u32::from(boot[13]);
        let fats = u32::from(boot[16]);
        let fat32 = boot[510..512] == [0x55, 0xAA]
            && u16_at(boot, 11) == 512
            && per_cluster.is_power_of_two()
            && fats > 0
            && u16_at(boot, 17) == 0
            && fat_blocks > 0;
        if !fat32 {
            return Err(Error::NoFileSystem);
        }
        let fat_start = start + u64::from(u16_at(boot, 14));
        let data_start = fat_start + u64::from(fats) * u64::from(fat_blocks);
        let total = u64::from(u32_at(boot, 32));
        let clusters = (start + total).saturating_sub(data_start) / u64::from(per_cluster);
        #[expect(clippy::cast_possible_truncation, reason = "a FAT32 count")]
        let max = (clusters.min(u64::from(fat_blocks) * u64::from(PER_BLOCK) - 2) + 1) as u32;
        if fats != FATS {
            // One FAT, or more than two: commit writes two.
            return Err(Error::NoFileSystem);
        }
        let mut volume = Self {
            fat_start,
            fat_blocks,
            data_start,
            per_cluster,
            max,
            root: u32_at(boot, 44),
            hint: 2,
            free: None,
            counting: Some(Count::default()),
            cache: None,
            free_entry: None,
            last_number: 0,
            queue: [None; QUEUE],
        };
        volume.scan_root(disk, *prefix)?;
        Ok(volume)
    }

    /// Blocks a cluster.
    #[must_use]
    pub fn cluster_blocks(&self) -> u32 {
        self.per_cluster
    }

    /// The volume's data area, in bytes.
    #[must_use]
    pub fn size_bytes(&self) -> u64 {
        u64::from(self.max - 1) * u64::from(self.per_cluster) * BLOCK_SIZE as u64
    }

    /// The free space in bytes, as [`Volume::count_free`] counted it and
    /// files changed it since. Before that, the space after the last
    /// cluster in use: free space or a little less, or more once files
    /// were deleted.
    #[must_use]
    pub fn free_bytes(&self) -> u64 {
        let clusters = self
            .free
            .unwrap_or_else(|| (self.max + 1).saturating_sub(self.hint));
        u64::from(clusters) * u64::from(self.per_cluster) * BLOCK_SIZE as u64
    }

    /// The first block of cluster `cluster`.
    #[must_use]
    pub fn cluster_start(&self, cluster: u32) -> u64 {
        self.data_start + u64::from(cluster - 2) * u64::from(self.per_cluster)
    }

    /// The next name for a file: `prefix`, four digits, then `ext`, as in
    /// `CALL0001.WAV`.
    pub fn numbered(&mut self, prefix: &[u8; 4], ext: &[u8; 3]) -> [u8; 11] {
        self.last_number = (self.last_number + 1) % 10_000;
        let mut name = [b' '; 11];
        name[..4].copy_from_slice(prefix);
        let mut n = self.last_number;
        for digit in name[4..8].iter_mut().rev() {
            *digit = b'0' + (n % 10) as u8;
            n /= 10;
        }
        name[8..].copy_from_slice(ext);
        name
    }

    /// Makes an empty file named `name` (8.3, space padded) in the root
    /// directory; its entry is written at its first [`Volume::commit`].
    /// The directory grows by a cluster if it has no free entry left.
    ///
    /// Nothing else may change the entry's directory block until the file's
    /// last commit, which writes the whole block.
    ///
    /// # Errors
    ///
    /// [`Error::DirectoryFull`] or [`Error::Full`] when the directory
    /// cannot grow, or the device's error.
    pub fn create<D: Disk>(
        &mut self,
        disk: &mut D,
        name: [u8; 11],
    ) -> Result<File, Error<D::Error>> {
        self.make_room(disk)?;
        let (block, entry, index) = self.free_entry.ok_or(Error::DirectoryFull)?;
        let mut dir = self.read_meta(disk, block)?;
        let e = &mut dir[entry * 32..entry * 32 + 32];
        e.fill(0);
        e[..11].copy_from_slice(&name);
        e[11] = ATTR_ARCHIVE;
        put16(e, 16, DATE);
        put16(e, 18, DATE);
        put16(e, 24, DATE);
        // The next free entry: further in this block, or past it.
        self.free_entry = self
            .next_free_entry(disk, block, entry + 1)?
            .map(|(block, entry)| (block, entry, index + 1));
        Ok(File {
            dir_block: block,
            dir,
            entry,
            index,
            first: 0,
            last: 0,
        })
    }

    /// The next free root entry's place in the root, for tests.
    #[cfg(test)]
    pub(crate) fn free_entry_index(&self) -> Option<u32> {
        self.free_entry.map(|(_, _, index)| index)
    }

    /// Makes sure the root directory has a free entry, adding a zeroed
    /// cluster to it if not; that writes the pending writes and the
    /// cluster now.
    ///
    /// # Errors
    ///
    /// [`Error::Full`], [`Error::DirectoryFull`] at 65,536 entries,
    /// or the device's error.
    pub fn make_room<D: Disk>(&mut self, disk: &mut D) -> Result<(), Error<D::Error>> {
        if self.free_entry.is_some() {
            return Ok(());
        }
        self.sync(disk)?;
        let mut last = self.root;
        let mut clusters = 1;
        // At most every cluster once, should the chain loop.
        for _ in 0..self.max {
            let next = self.get(disk, last)?;
            if !(2..=self.max).contains(&next) {
                break;
            }
            last = next;
            clusters += 1;
        }
        #[expect(clippy::cast_possible_truncation, reason = "16")]
        let per_block = DIR_PER_BLOCK as u32;
        let index = clusters * self.per_cluster * per_block;
        if index >= MAX_ROOT_ENTRIES {
            return Err(Error::DirectoryFull);
        }
        let start = self.grow_root(disk, last)?;
        self.free_entry = Some((start, 0, index));
        Ok(())
    }

    /// Whether an entry in the root directory, of any kind, has `name`
    /// (8.3, space padded).
    ///
    /// # Errors
    ///
    /// The device's error, or [`Error::Corrupt`].
    pub fn name_taken<D: Disk>(
        &self,
        disk: &mut D,
        name: &[u8; 11],
    ) -> Result<bool, Error<D::Error>> {
        #[expect(clippy::cast_possible_truncation, reason = "16")]
        let per_block = DIR_PER_BLOCK as u32;
        let mut index = 0;
        while let Some(block) = self.root_block(disk, index)? {
            let b = self.read_meta(disk, block)?;
            for e in b.chunks(32) {
                if e[0] == 0 {
                    return Ok(false);
                }
                let long = e[11] & ATTR_LONG_NAME == ATTR_LONG_NAME;
                if e[0] != DELETED && !long && e[..11] == *name {
                    return Ok(true);
                }
            }
            index += per_block;
        }
        Ok(false)
    }

    /// Adds a cluster to `file`, and returns its first block. Only the FAT
    /// in memory changes; writes may queue up as it moves to another FAT
    /// block.
    ///
    /// # Errors
    ///
    /// [`Error::Full`], [`Error::QueueFull`] (take the pending writes
    /// first), or the device's error.
    pub fn allocate<D: Disk>(
        &mut self,
        disk: &mut D,
        file: &mut File,
    ) -> Result<u64, Error<D::Error>> {
        let cluster = self.find_free(disk)?;
        if file.last == 0 {
            file.first = cluster;
        } else {
            self.set(disk, file.last, cluster)?;
        }
        self.set(disk, cluster, EOC)?;
        file.last = cluster;
        self.hint = cluster + 1;
        Ok(self.cluster_start(cluster))
    }

    /// Queues the writes that make `file` `size` bytes long on the card:
    /// its FAT block (both copies) and its directory entry. The data must
    /// be written by then.
    ///
    /// # Errors
    ///
    /// [`Error::QueueFull`]: take the pending writes first.
    pub fn commit<E>(&mut self, file: &mut File, size: u32) -> Result<(), Error<E>> {
        if self.queue.iter().filter(|w| w.is_none()).count() < 3 {
            return Err(Error::QueueFull);
        }
        self.flush_cache();
        let e = &mut file.dir[file.entry * 32..file.entry * 32 + 32];
        let [lo0, lo1, hi0, hi1] = file.first.to_le_bytes();
        e[20..22].copy_from_slice(&[hi0, hi1]);
        e[26..28].copy_from_slice(&[lo0, lo1]);
        put32(e, 28, size);
        self.push(&Write {
            block: file.dir_block,
            data: file.dir,
        });
        Ok(())
    }

    /// The next pending write, oldest first.
    pub fn take_write(&mut self) -> Option<Write> {
        let first = self.queue.iter().position(Option::is_some)?;
        let write = self.queue[first].take();
        self.queue[first..].rotate_left(1);
        write
    }

    /// Writes everything pending, synchronously.
    ///
    /// # Errors
    ///
    /// The device's error.
    pub fn sync<D: Disk>(&mut self, disk: &mut D) -> Result<(), Error<D::Error>> {
        while let Some(w) = self.take_write() {
            disk.write(w.block, &[w.data])?;
        }
        Ok(())
    }

    fn push(&mut self, write: &Write) {
        // Callers checked for room.
        if let Some(slot) = self.queue.iter_mut().find(|w| w.is_none()) {
            *slot = Some(*write);
        }
    }

    /// Queues the cached FAT block, both copies, if it changed.
    fn flush_cache(&mut self) {
        let Some(cache) = self.cache.as_mut().filter(|c| c.dirty) else {
            return;
        };
        cache.dirty = false;
        let (index, data) = (cache.index, cache.data);
        for copy in 0..u64::from(FATS) {
            let block = self.fat_start + copy * u64::from(self.fat_blocks) + u64::from(index);
            self.push(&Write { block, data });
        }
    }

    /// Makes FAT block `index` the cached one.
    fn load<D: Disk>(&mut self, disk: &mut D, index: u32) -> Result<(), Error<D::Error>> {
        if self.cache.is_some_and(|c| c.index == index) {
            return Ok(());
        }
        if self.cache.is_some_and(|c| c.dirty) {
            if self.queue.iter().filter(|w| w.is_none()).count() < 2 {
                return Err(Error::QueueFull);
            }
            self.flush_cache();
        }
        // A queued write of the block is newer than the card's copy.
        let block = self.fat_start + u64::from(index);
        let mut b = [[0; BLOCK_SIZE]];
        match self.queue.iter().rev().flatten().find(|w| w.block == block) {
            Some(w) => b[0] = w.data,
            None => disk.read(block, &mut b)?,
        }
        self.cache = Some(Cached {
            index,
            data: b[0],
            dirty: false,
        });
        Ok(())
    }

    fn get<D: Disk>(&mut self, disk: &mut D, cluster: u32) -> Result<u32, Error<D::Error>> {
        self.load(disk, cluster / PER_BLOCK)?;
        let data = self.cache.as_ref().map_or([0; BLOCK_SIZE], |c| c.data);
        Ok(u32_at(&data, (cluster % PER_BLOCK) as usize * 4) & ENTRY_MASK)
    }

    fn set<D: Disk>(
        &mut self,
        disk: &mut D,
        cluster: u32,
        value: u32,
    ) -> Result<(), Error<D::Error>> {
        self.load(disk, cluster / PER_BLOCK)?;
        if let Some(cache) = self.cache.as_mut() {
            let at = (cluster % PER_BLOCK) as usize * 4;
            // The top four bits are reserved: keep them.
            let old = u32_at(&cache.data, at);
            put32(
                &mut cache.data,
                at,
                (old & !ENTRY_MASK) | (value & ENTRY_MASK),
            );
            cache.dirty = true;
        }
        Ok(())
    }

    /// The first free cluster from the hint on. Space freed before the
    /// hint is found only by [`Volume::count_free`]: looking back over the
    /// whole FAT here would stall a recording on a full card.
    fn find_free<D: Disk>(&mut self, disk: &mut D) -> Result<u32, Error<D::Error>> {
        for cluster in self.hint..=self.max {
            if self.get(disk, cluster)? == FREE {
                self.hint = cluster;
                // Its caller takes it.
                self.free = self.free.map(|n| n.saturating_sub(1));
                self.counted(cluster, false);
                return Ok(cluster);
            }
        }
        Err(Error::Full)
    }

    /// Whether the free clusters are still being counted: until then,
    /// [`Volume::free_bytes`] is a guess.
    #[must_use]
    pub fn counting(&self) -> bool {
        self.counting.is_some()
    }

    /// Counts the free clusters on, for [`Volume::free_bytes`], and finds
    /// the first, so that growing files later reads little of the FAT:
    /// reads the next `buf` of the FAT (a 64 GB card's FAT is 7.5 MB), so
    /// that each step is short. Files may grow and be deleted between
    /// steps. True once the count is done.
    ///
    /// # Errors
    ///
    /// The device's error.
    ///
    /// # Panics
    ///
    /// If `buf` is empty.
    pub fn count_free<D: Disk>(
        &mut self,
        disk: &mut D,
        buf: &mut [Block],
    ) -> Result<bool, Error<D::Error>> {
        assert!(!buf.is_empty(), "a buffer to read the FAT into");
        let Some(mut count) = self.counting else {
            return Ok(true);
        };
        // The card's FAT as it stands.
        self.flush_cache();
        self.sync(disk)?;
        let blocks = self.max / PER_BLOCK + 1;
        let n = (blocks - count.block).min(u32::try_from(buf.len()).unwrap_or(u32::MAX));
        let chunk = &mut buf[..n as usize];
        disk.read(self.fat_start + u64::from(count.block), chunk)?;
        for (b, data) in chunk.iter().enumerate() {
            for (i, e) in data.chunks(4).enumerate() {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "a block of the buffer, and 128 a block"
                )]
                let cluster = (count.block + b as u32) * PER_BLOCK + i as u32;
                let value = u32::from_le_bytes([e[0], e[1], e[2], e[3]]) & ENTRY_MASK;
                if (2..=self.max).contains(&cluster) && value == FREE {
                    count.free += 1;
                    count.first = count.first.or(Some(cluster));
                }
            }
        }
        count.block += n;
        if count.block < blocks {
            self.counting = Some(count);
            return Ok(false);
        }
        self.counting = None;
        self.free = Some(count.free);
        self.hint = count.first.unwrap_or(self.max + 1);
        Ok(true)
    }

    /// Counts the free clusters from the start, all at once: as
    /// [`Volume::count_free`], calling `progress` before each `buf`, for a
    /// watchdog.
    ///
    /// # Errors
    ///
    /// [`Error::Full`], or the device's error.
    ///
    /// # Panics
    ///
    /// If `buf` is empty.
    pub fn seek_free<D: Disk>(
        &mut self,
        disk: &mut D,
        buf: &mut [Block],
        mut progress: impl FnMut(),
    ) -> Result<(), Error<D::Error>> {
        self.counting = Some(Count::default());
        loop {
            progress();
            if self.count_free(disk, buf)? {
                break;
            }
        }
        if self.free == Some(0) {
            return Err(Error::Full);
        }
        Ok(())
    }

    /// Keeps a count under way right as `cluster` is taken or freed: the
    /// FAT blocks it has read no longer say so.
    fn counted(&mut self, cluster: u32, freed: bool) {
        let Some(count) = self.counting.as_mut() else {
            return;
        };
        if cluster / PER_BLOCK >= count.block {
            return;
        }
        if freed {
            count.free += 1;
            count.first = Some(count.first.map_or(cluster, |f| f.min(cluster)));
        } else {
            count.free = count.free.saturating_sub(1);
        }
    }

    /// A metadata block as it will be: a queued write of it, or the card's.
    fn read_meta<D: Disk>(&self, disk: &mut D, block: u64) -> Result<Block, Error<D::Error>> {
        if let Some(w) = self.queue.iter().rev().flatten().find(|w| w.block == block) {
            return Ok(w.data);
        }
        let mut b = [[0; BLOCK_SIZE]];
        disk.read(block, &mut b)?;
        Ok(b[0])
    }

    /// The FAT's entry for `cluster`, without disturbing the cached block
    /// a recording grows through.
    fn peek<D: Disk>(&self, disk: &mut D, cluster: u32) -> Result<u32, Error<D::Error>> {
        if !(2..=self.max).contains(&cluster) {
            return Err(Error::Corrupt);
        }
        let index = cluster / PER_BLOCK;
        let data = match self.cache.filter(|c| c.index == index) {
            Some(c) => c.data,
            None => self.read_meta(disk, self.fat_start + u64::from(index))?,
        };
        Ok(u32_at(&data, (cluster % PER_BLOCK) as usize * 4) & ENTRY_MASK)
    }

    /// The block holding root directory entry `index`: `None` past the
    /// directory's last cluster.
    fn root_block<D: Disk>(
        &self,
        disk: &mut D,
        index: u32,
    ) -> Result<Option<u64>, Error<D::Error>> {
        #[expect(clippy::cast_possible_truncation, reason = "16")]
        let per_block = DIR_PER_BLOCK as u32;
        let per_cluster = self.per_cluster * per_block;
        let mut cluster = self.root;
        for _ in 0..index / per_cluster {
            cluster = self.peek(disk, cluster)?;
        }
        if !(2..=self.max).contains(&cluster) {
            return Ok(None);
        }
        Ok(Some(
            self.cluster_start(cluster) + u64::from(index % per_cluster / per_block),
        ))
    }

    /// The first file in the root directory at entry `from` or after:
    /// files only, not folders, the label or long names' parts.
    ///
    /// # Errors
    ///
    /// The device's error, or [`Error::Corrupt`].
    pub fn file_from<D: Disk>(
        &self,
        disk: &mut D,
        from: u32,
    ) -> Result<Option<Entry>, Error<D::Error>> {
        #[expect(clippy::cast_possible_truncation, reason = "16")]
        let per_block = DIR_PER_BLOCK as u32;
        let mut index = from;
        loop {
            let Some(block) = self.root_block(disk, index)? else {
                return Ok(None);
            };
            let b = self.read_meta(disk, block)?;
            let base = index - index % per_block;
            for i in index % per_block..per_block {
                let at = i as usize * 32;
                let e = &b[at..at + 32];
                if e[0] == 0 {
                    return Ok(None);
                }
                let skip = e[0] == DELETED
                    || e[11] & ATTR_LONG_NAME == ATTR_LONG_NAME
                    || e[11] & (ATTR_DIRECTORY | ATTR_VOLUME) != 0;
                if !skip {
                    return Ok(Some(Entry::parse(base + i, e)));
                }
            }
            index = base + per_block;
        }
    }

    /// The file named `name` in the root directory, if there is one:
    /// reads the directory once, in order, calling `tick` after each block
    /// (for a watchdog), unlike [`Volume::file_from`], which walks the
    /// root's chain from its start for each block.
    ///
    /// # Errors
    ///
    /// The device's error.
    pub fn find<D: Disk>(
        &self,
        disk: &mut D,
        name: &[u8; 11],
        mut tick: impl FnMut(),
    ) -> Result<Option<Entry>, Error<D::Error>> {
        #[expect(clippy::cast_possible_truncation, reason = "16")]
        let per_block = DIR_PER_BLOCK as u32;
        let mut cluster = self.root;
        let mut index = 0;
        // At most the root's largest size, should the chain loop.
        while (2..=self.max).contains(&cluster) && index < MAX_ROOT_ENTRIES {
            for block in 0..self.per_cluster {
                let b = self.read_meta(disk, self.cluster_start(cluster) + u64::from(block))?;
                tick();
                for (i, e) in b.chunks(32).enumerate() {
                    if e[0] == 0 {
                        return Ok(None);
                    }
                    let skip = e[0] == DELETED
                        || e[11] & ATTR_LONG_NAME == ATTR_LONG_NAME
                        || e[11] & (ATTR_DIRECTORY | ATTR_VOLUME) != 0;
                    if !skip && e[..11] == *name {
                        #[expect(clippy::cast_possible_truncation, reason = "16 a block")]
                        return Ok(Some(Entry::parse(index + i as u32, e)));
                    }
                }
                index += per_block;
            }
            cluster = self.peek(disk, cluster)?;
        }
        Ok(None)
    }

    /// The file at root directory entry `index`, if there is one.
    ///
    /// # Errors
    ///
    /// The device's error, or [`Error::Corrupt`].
    pub fn file<D: Disk>(
        &self,
        disk: &mut D,
        index: u32,
    ) -> Result<Option<Entry>, Error<D::Error>> {
        Ok(self.file_from(disk, index)?.filter(|e| e.index == index))
    }

    /// Reads `entry`'s bytes from `offset` into `out`: as many as fit, or
    /// as the file has past `offset`. `cursor` keeps where the cluster
    /// chain was left, for the next read.
    ///
    /// # Errors
    ///
    /// The device's error, or [`Error::Corrupt`].
    pub fn read<D: Disk>(
        &self,
        disk: &mut D,
        entry: &Entry,
        cursor: &mut Cursor,
        offset: u32,
        out: &mut [u8],
    ) -> Result<usize, Error<D::Error>> {
        #[expect(clippy::cast_possible_truncation, reason = "512")]
        let block_bytes = BLOCK_SIZE as u32;
        let cluster_bytes = self.per_cluster * block_bytes;
        let want = u32::try_from(out.len()).unwrap_or(u32::MAX);
        let end = entry.size.min(offset.saturating_add(want));
        if cursor.first != entry.first || cursor.cluster == 0 {
            *cursor = Cursor {
                first: entry.first,
                index: 0,
                cluster: entry.first,
            };
        }
        let mut buf = [[0u8; BLOCK_SIZE]; READ_BLOCKS];
        let mut at = offset;
        while at < end {
            let index = at / cluster_bytes;
            if index < cursor.index {
                cursor.index = 0;
                cursor.cluster = entry.first;
            }
            while cursor.index < index {
                cursor.cluster = self.peek(disk, cursor.cluster)?;
                cursor.index += 1;
            }
            if !(2..=self.max).contains(&cursor.cluster) {
                return Err(Error::Corrupt);
            }
            let within = at % cluster_bytes;
            let skip = (within % block_bytes) as usize;
            let stop = end.min((index + 1) * cluster_bytes);
            let bytes = (stop - at) as usize;
            let blocks = (skip + bytes).div_ceil(BLOCK_SIZE).min(READ_BLOCKS);
            let first = self.cluster_start(cursor.cluster) + u64::from(within / block_bytes);
            disk.read(first, &mut buf[..blocks])?;
            let n = bytes.min(blocks * BLOCK_SIZE - skip);
            let from = (at - offset) as usize;
            out[from..from + n].copy_from_slice(&buf.as_flattened()[skip..skip + n]);
            #[expect(clippy::cast_possible_truncation, reason = "at most 4 KiB")]
            {
                at += n as u32;
            }
        }
        Ok((at - offset) as usize)
    }

    /// Deletes the file at root directory entry `index`: marks its entry
    /// deleted, then frees its clusters, writing it all now, the pending
    /// writes first. Its space is used again from the next cluster a file
    /// takes.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`], [`Error::Corrupt`], or the device's error.
    pub fn delete<D: Disk>(&mut self, disk: &mut D, index: u32) -> Result<(), Error<D::Error>> {
        let entry = self.file(disk, index)?.ok_or(Error::NotFound)?;
        let block = self.root_block(disk, index)?.ok_or(Error::NotFound)?;
        self.sync(disk)?;
        let mut b = self.read_meta(disk, block)?;
        b[(index as usize % DIR_PER_BLOCK) * 32] = DELETED;
        disk.write(block, &[b])?;
        let mut cluster = entry.first;
        let mut lowest = u32::MAX;
        // At most every cluster once, should the chain loop.
        for _ in 0..self.max {
            if !(2..=self.max).contains(&cluster) {
                break;
            }
            // Moving to another FAT block queues two writes.
            if self.queue.iter().filter(|w| w.is_none()).count() < 2 {
                self.sync(disk)?;
            }
            let next = self.get(disk, cluster)?;
            if next == FREE {
                // Freed already: the chain looped back on itself. No
                // cluster in a chain is free.
                break;
            }
            self.set(disk, cluster, FREE)?;
            self.free = self.free.map(|n| n + 1);
            self.counted(cluster, true);
            lowest = lowest.min(cluster);
            cluster = next;
        }
        self.flush_cache();
        self.sync(disk)?;
        self.hint = self.hint.min(lowest);
        Ok(())
    }

    /// Finds where the root directory's entries end, and the highest
    /// `prefix` number before that. Entries go after the end only: one
    /// freed earlier is not reused, so every entry after a free one is
    /// free too. If the end is in the directory's last cluster, adds a
    /// cluster, so there is room for at least a cluster's entries.
    fn scan_root<D: Disk>(&mut self, disk: &mut D, prefix: [u8; 4]) -> Result<(), Error<D::Error>> {
        let mut highest = 0;
        let mut cluster = self.root;
        let mut b = [[0; BLOCK_SIZE]];
        let mut end = None;
        let mut last = cluster;
        // Entries looked at so far: the end's place in the root.
        let mut seen = 0;
        for _ in 0..self.max {
            if !(2..=self.max).contains(&cluster) {
                break;
            }
            last = cluster;
            for i in 0..u64::from(self.per_cluster) {
                let block = self.cluster_start(cluster) + i;
                disk.read(block, &mut b)?;
                for (index, e) in b[0].chunks(32).enumerate() {
                    if e[0] == 0 {
                        end = end.or(Some((block, index, cluster, seen)));
                    }
                    seen += 1;
                    if end.is_some()
                        || e[0] == 0xE5
                        || e[11] & ATTR_LONG_NAME == ATTR_LONG_NAME
                        || e[..4] != prefix
                    {
                        continue;
                    }
                    let digits = &e[4..8];
                    if digits.iter().all(u8::is_ascii_digit) {
                        let n = digits.iter().fold(0, |n, d| n * 10 + u32::from(d - b'0'));
                        highest = highest.max(n);
                    }
                }
                if end.is_some() {
                    break;
                }
            }
            if end.is_some() {
                break;
            }
            cluster = self.get(disk, cluster)?;
        }
        self.last_number = highest;
        let at_end = end.is_none_or(|(_, _, c, _)| {
            self.get(disk, c)
                .is_ok_and(|n| !(2..=self.max).contains(&n))
        });
        if at_end {
            let added = self.grow_root(disk, last)?;
            end = end.or(Some((added, 0, 0, seen)));
        }
        self.free_entry = end.map(|(block, index, _, at)| (block, index, at));
        Ok(())
    }

    /// Adds a zeroed cluster after `last`, the root directory's last, and
    /// writes it all now: its first block.
    fn grow_root<D: Disk>(&mut self, disk: &mut D, last: u32) -> Result<u64, Error<D::Error>> {
        let cluster = self.find_free(disk)?;
        let start = self.cluster_start(cluster);
        let zeros = [[0u8; BLOCK_SIZE]; 16];
        for at in (0..u64::from(self.per_cluster)).step_by(zeros.len()) {
            let n = (u64::from(self.per_cluster) - at).min(zeros.len() as u64);
            #[expect(clippy::cast_possible_truncation, reason = "at most 16")]
            disk.write(start + at, &zeros[..n as usize])?;
        }
        self.set(disk, cluster, EOC)?;
        self.set(disk, last, cluster)?;
        self.flush_cache();
        self.sync(disk)?;
        Ok(start)
    }

    /// The first free entry from `index` in `block` on, within the root.
    fn next_free_entry<D: Disk>(
        &mut self,
        disk: &mut D,
        block: u64,
        index: usize,
    ) -> Result<Option<(u64, usize)>, Error<D::Error>> {
        if index < DIR_PER_BLOCK {
            return Ok(Some((block, index)));
        }
        // The next block: in the same cluster, or the next one of the root.
        let start = block + 1;
        let cluster = u32::try_from((block - self.data_start) / u64::from(self.per_cluster))
            .map_or(0, |c| c + 2);
        if start < self.cluster_start(cluster) + u64::from(self.per_cluster) {
            return Ok(Some((start, 0)));
        }
        let next = self.get(disk, cluster)?;
        Ok((2..=self.max)
            .contains(&next)
            .then(|| (self.cluster_start(next), 0)))
    }
}

#[cfg(test)]
pub(crate) mod tests;
