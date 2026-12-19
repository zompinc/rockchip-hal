#![expect(
    clippy::cast_possible_truncation,
    reason = "test patterns and sizes, all small"
)]

extern crate std;

use super::*;
use std::{
    collections::BTreeMap,
    io::{self, Read, Seek, SeekFrom},
    vec,
    vec::Vec,
};

/// A card in memory, with only the blocks written stored.
pub(crate) struct Memory {
    blocks: u64,
    data: BTreeMap<u64, Block>,
}

impl Memory {
    pub(crate) fn new(mib: u64) -> Self {
        Self {
            blocks: mib * 2048,
            data: BTreeMap::new(),
        }
    }
}

impl Disk for Memory {
    type Error = ();

    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn read(&mut self, start: u64, buf: &mut [Block]) -> Result<(), ()> {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = self
                .data
                .get(&(start + i as u64))
                .copied()
                .unwrap_or([0; BLOCK_SIZE]);
        }
        Ok(())
    }

    fn write(&mut self, start: u64, buf: &[Block]) -> Result<(), ()> {
        assert!(start + buf.len() as u64 <= self.blocks, "past the end");
        for (i, b) in buf.iter().enumerate() {
            self.data.insert(start + i as u64, *b);
        }
        Ok(())
    }
}

/// The partition as a byte stream, for fatfs.
pub(crate) struct Partition<'a> {
    disk: &'a mut Memory,
    start: u64,
    len: u64,
    pos: u64,
}

impl<'a> Partition<'a> {
    pub(crate) fn new(disk: &'a mut Memory) -> Self {
        let (start, blocks) = partition(disk).unwrap().unwrap();
        Self {
            disk,
            start,
            len: blocks * 512,
            pos: 0,
        }
    }
}

impl Read for Partition<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(512 - (self.pos % 512) as usize);
        let mut b = [[0; BLOCK_SIZE]];
        Disk::read(self.disk, self.start + self.pos / 512, &mut b).unwrap();
        let at = (self.pos % 512) as usize;
        buf[..n].copy_from_slice(&b[0][at..at + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl io::Write for Partition<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(512 - (self.pos % 512) as usize);
        let block = self.start + self.pos / 512;
        let mut b = [[0; BLOCK_SIZE]];
        Disk::read(self.disk, block, &mut b).unwrap();
        let at = (self.pos % 512) as usize;
        b[0][at..at + n].copy_from_slice(&buf[..n]);
        Disk::write(self.disk, block, &b).unwrap();
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Partition<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.pos = match to {
            SeekFrom::Start(p) => p,
            SeekFrom::Current(d) => self.pos.checked_add_signed(d).unwrap(),
            SeekFrom::End(d) => self.len.checked_add_signed(d).unwrap(),
        };
        Ok(self.pos)
    }
}

/// The smallest card that takes a FAT32 partition after the boot area:
/// 80 MiB, then 320 MiB of 4 KiB clusters.
pub(crate) fn formatted() -> Memory {
    let mut disk = Memory::new(400);
    let (start, blocks) = make_partition(&mut disk, 0xCA11_F11E).unwrap();
    format(
        &mut disk,
        start,
        blocks,
        *b"CALLS      ",
        0x1234_5678,
        || {},
    )
    .unwrap();
    disk
}

fn open(disk: &mut Memory) -> Volume {
    let (start, _) = partition(disk).unwrap().unwrap();
    Volume::open(disk, start, b"CALL").unwrap()
}

/// Writes a file of `clusters` clusters of a pattern, committing after
/// each `commit_every`: its bytes.
fn record(disk: &mut Memory, volume: &mut Volume, clusters: usize, commit_every: usize) -> Vec<u8> {
    let name = volume.numbered(b"CALL", b"WAV");
    let mut file = volume.create(disk, name).unwrap();
    let per = volume.cluster_blocks() as usize;
    let mut bytes = Vec::new();
    for c in 0..clusters {
        let at = volume.allocate(disk, &mut file).unwrap();
        let blocks: Vec<Block> = (0..per)
            .map(|b| core::array::from_fn(|i| (i + b * 7 + c * 13) as u8))
            .collect();
        Disk::write(disk, at, &blocks).unwrap();
        bytes.extend(blocks.iter().flatten());
        volume.sync(disk).unwrap();
        if (c + 1) % commit_every == 0 || c + 1 == clusters {
            volume.commit::<()>(&mut file, bytes.len() as u32).unwrap();
            volume.sync(disk).unwrap();
        }
    }
    bytes
}

pub(crate) fn names(disk: &mut Memory) -> Vec<std::string::String> {
    let fs = fatfs::FileSystem::new(Partition::new(disk), fatfs::FsOptions::new()).unwrap();
    fs.root_dir()
        .iter()
        .map(|e| e.unwrap().short_file_name())
        .collect()
}

pub(crate) fn contents(disk: &mut Memory, name: &str) -> Vec<u8> {
    let fs = fatfs::FileSystem::new(Partition::new(disk), fatfs::FsOptions::new()).unwrap();
    let mut out = Vec::new();
    fs.root_dir()
        .open_file(name)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

#[test]
fn the_partition_starts_after_the_slots_and_is_aligned() {
    let mut disk = Memory::new(400);
    assert_eq!(partition(&mut disk), Ok(None));
    let (start, blocks) = make_partition(&mut disk, 0xCA11_F11E).unwrap();
    assert_eq!((start, blocks), (PARTITION_START, 320 * 2048));
    assert_eq!(partition(&mut disk), Ok(Some((start, blocks))));
    let mut mbr = [[0; BLOCK_SIZE]];
    Disk::read(&mut disk, 0, &mut mbr).unwrap();
    assert_eq!(mbr[0][440..444], 0xCA11_F11E_u32.to_le_bytes());
    assert_eq!(
        make_partition(&mut Memory::new(100), 1),
        Err(Error::TooSmall)
    );
}

#[test]
fn a_pc_reads_the_formatted_volume() {
    let mut disk = formatted();
    let fs = fatfs::FileSystem::new(Partition::new(&mut disk), fatfs::FsOptions::new()).unwrap();
    assert_eq!(fs.fat_type(), fatfs::FatType::Fat32);
    assert_eq!(fs.volume_label(), "CALLS");
    assert_eq!(fs.volume_id(), 0x1234_5678);
    assert_eq!(fs.root_dir().iter().count(), 0);
    let stats = fs.stats().unwrap();
    assert!(stats.free_clusters() > 65_000);
}

#[test]
fn the_data_area_is_on_a_4_mib_boundary() {
    let mut disk = formatted();
    let volume = open(&mut disk);
    assert_eq!(volume.cluster_start(2) % ALIGN, 0);
    assert_eq!(volume.cluster_blocks(), 8);
}

#[test]
fn files_grown_a_cluster_at_a_time_read_back() {
    let mut disk = formatted();
    let mut volume = open(&mut disk);
    // Past a FAT block's 128 entries, and committed as it grows.
    let first = record(&mut disk, &mut volume, 300, 50);
    let second = record(&mut disk, &mut volume, 3, 1);
    assert_eq!(names(&mut disk), ["CALL0001.WAV", "CALL0002.WAV"]);
    assert_eq!(contents(&mut disk, "CALL0001.WAV"), first);
    assert_eq!(contents(&mut disk, "CALL0002.WAV"), second);
}

#[test]
fn a_file_committed_part_way_has_what_was_committed() {
    let mut disk = formatted();
    let mut volume = open(&mut disk);
    let name = volume.numbered(b"CALL", b"WAV");
    let mut file = volume.create(&mut disk, name).unwrap();
    let at = volume.allocate(&mut disk, &mut file).unwrap();
    Disk::write(&mut disk, at, &[[7; BLOCK_SIZE]; 8]).unwrap();
    volume.commit::<()>(&mut file, 4096).unwrap();
    volume.sync(&mut disk).unwrap();
    // A second cluster, written but not committed: a power cut here.
    let at = volume.allocate(&mut disk, &mut file).unwrap();
    Disk::write(&mut disk, at, &[[8; BLOCK_SIZE]; 8]).unwrap();
    assert_eq!(contents(&mut disk, "CALL0001.WAV"), [7; 4096]);
}

#[test]
fn numbering_goes_on_after_a_restart() {
    let mut disk = formatted();
    let mut volume = open(&mut disk);
    record(&mut disk, &mut volume, 1, 1);
    record(&mut disk, &mut volume, 1, 1);
    let mut volume = open(&mut disk);
    assert_eq!(&volume.numbered(b"CALL", b"WAV"), b"CALL0003WAV");
}

#[test]
fn files_a_pc_wrote_are_left_alone() {
    let mut disk = formatted();
    {
        let fs =
            fatfs::FileSystem::new(Partition::new(&mut disk), fatfs::FsOptions::new()).unwrap();
        let mut f = fs.root_dir().create_file("Notes about calls.txt").unwrap();
        io::Write::write_all(&mut f, &[b'x'; 10_000]).unwrap();
        fs.root_dir().create_file("CALL0041.WAV").unwrap();
    }
    let mut volume = open(&mut disk);
    let ours = record(&mut disk, &mut volume, 4, 2);
    let mut names = names(&mut disk);
    names.sort();
    assert_eq!(names, ["CALL0041.WAV", "CALL0042.WAV", "NOTESA~1.TXT"]);
    assert_eq!(contents(&mut disk, "CALL0042.WAV"), ours);
    assert_eq!(contents(&mut disk, "Notes about calls.txt"), [b'x'; 10_000]);
}

#[test]
fn the_root_directory_grows_past_a_cluster() {
    let mut disk = formatted();
    // 128 entries a 4 KiB cluster: the label and 200 files need two more.
    for _ in 0..4 {
        let mut volume = open(&mut disk);
        for _ in 0..50 {
            record(&mut disk, &mut volume, 1, 1);
        }
    }
    let names = names(&mut disk);
    assert_eq!(names.len(), 200);
    assert_eq!(names[199], "CALL0200.WAV");
}

#[test]
fn space_a_pc_freed_is_found_at_mount() {
    let mut disk = formatted();
    let mut volume = open(&mut disk);
    record(&mut disk, &mut volume, 10, 10);
    record(&mut disk, &mut volume, 10, 10);
    {
        let fs =
            fatfs::FileSystem::new(Partition::new(&mut disk), fatfs::FsOptions::new()).unwrap();
        fs.root_dir().remove("CALL0001.WAV").unwrap();
    }
    let mut volume = open(&mut disk);
    let mut blocks = 0;
    volume
        .seek_free(&mut disk, &mut [[0; BLOCK_SIZE]; 4], || blocks += 1)
        .unwrap();
    let name = volume.numbered(b"CALL", b"WAV");
    let mut file = volume.create(&mut disk, name).unwrap();
    let at = volume.allocate(&mut disk, &mut file).unwrap();
    // Clusters 2 and 3 are the root directory, grown at the first mount;
    // CALL0001 had 4 to 13.
    assert_eq!(at, volume.cluster_start(4));
}

#[test]
fn a_full_volume_says_so() {
    let mut disk = formatted();
    let mut volume = open(&mut disk);
    let name = volume.numbered(b"CALL", b"WAV");
    let mut file = volume.create(&mut disk, name).unwrap();
    let mut error = None;
    for _ in 0..100_000 {
        if let Err(e) = volume.allocate(&mut disk, &mut file) {
            error = Some(e);
            break;
        }
        volume.sync(&mut disk).unwrap();
    }
    assert_eq!(error, Some(Error::Full));
    assert_eq!(volume.allocate(&mut disk, &mut file), Err(Error::Full));
}

/// Every file `file_from` finds, from the start.
fn listed(disk: &mut Memory, volume: &Volume) -> Vec<Entry> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(e) = volume.file_from(disk, from).unwrap() {
        from = e.index + 1;
        found.push(e);
    }
    found
}

fn name(e: &Entry) -> std::string::String {
    let base = core::str::from_utf8(&e.name[..8]).unwrap().trim_end();
    let ext = core::str::from_utf8(&e.name[8..]).unwrap().trim_end();
    std::format!("{base}.{ext}")
}

#[test]
fn the_listing_is_the_files_a_pc_sees() {
    let mut disk = formatted();
    {
        let fs =
            fatfs::FileSystem::new(Partition::new(&mut disk), fatfs::FsOptions::new()).unwrap();
        let mut f = fs.root_dir().create_file("Notes about calls.txt").unwrap();
        io::Write::write_all(&mut f, &[b'x'; 10_000]).unwrap();
        fs.root_dir().create_dir("Old calls").unwrap();
    }
    let mut volume = open(&mut disk);
    let first = record(&mut disk, &mut volume, 3, 3);
    record(&mut disk, &mut volume, 1, 1);
    let found = listed(&mut disk, &volume);
    let names: Vec<_> = found.iter().map(name).collect();
    // The label, the long name's parts and the folder are not files.
    assert_eq!(names, ["NOTESA~1.TXT", "CALL0001.WAV", "CALL0002.WAV"]);
    assert_eq!(found[0].size, 10_000);
    assert_eq!(found[1].size as usize, first.len());
    assert_eq!(
        volume.file(&mut disk, found[1].index).unwrap(),
        Some(found[1])
    );
    assert_eq!(volume.file(&mut disk, found[1].index - 1).unwrap(), None);
}

#[test]
fn a_file_reads_back_from_any_offset() {
    let mut disk = formatted();
    let mut volume = open(&mut disk);
    let bytes = record(&mut disk, &mut volume, 5, 5);
    let entry = listed(&mut disk, &volume)[0];
    let mut cursor = Cursor::default();
    // As MTP sends it: 4084 bytes after the container's header, then 4 KiB
    // pieces, none on a block's boundary.
    let mut back = vec![0; 4084];
    assert_eq!(
        volume
            .read(&mut disk, &entry, &mut cursor, 0, &mut back)
            .unwrap(),
        4084
    );
    let mut piece = [0; 4096];
    loop {
        let at = back.len() as u32;
        let n = volume
            .read(&mut disk, &entry, &mut cursor, at, &mut piece)
            .unwrap();
        if n == 0 {
            break;
        }
        back.extend_from_slice(&piece[..n]);
    }
    assert_eq!(back, bytes);
    // Going back starts the chain again.
    let mut some = [0; 700];
    assert_eq!(
        volume
            .read(&mut disk, &entry, &mut cursor, 5000, &mut some)
            .unwrap(),
        700
    );
    assert_eq!(some[..], bytes[5000..5700]);
}

#[test]
fn a_deleted_file_is_gone_and_its_space_used_again() {
    let mut disk = formatted();
    let mut volume = open(&mut disk);
    record(&mut disk, &mut volume, 10, 10);
    let second = record(&mut disk, &mut volume, 10, 10);
    let index = listed(&mut disk, &volume)[0].index;
    let free = volume.free_bytes();
    volume.delete(&mut disk, index).unwrap();
    assert_eq!(volume.delete(&mut disk, index), Err(Error::NotFound));
    assert!(volume.free_bytes() > free);
    assert_eq!(names(&mut disk), ["CALL0002.WAV"]);
    assert_eq!(contents(&mut disk, "CALL0002.WAV"), second);
    // CALL0001 had clusters 4 to 13, after the root directory's two.
    let name = volume.numbered(b"CALL", b"WAV");
    let mut file = volume.create(&mut disk, name).unwrap();
    let at = volume.allocate(&mut disk, &mut file).unwrap();
    assert_eq!(at, volume.cluster_start(4));
}

#[test]
fn a_new_file_knows_its_place_in_the_listing() {
    let mut disk = formatted();
    {
        let fs =
            fatfs::FileSystem::new(Partition::new(&mut disk), fatfs::FsOptions::new()).unwrap();
        fs.root_dir().create_file("Notes about calls.txt").unwrap();
    }
    // Over remounts, and past the root directory's first clusters.
    let mut made = Vec::new();
    for _ in 0..3 {
        let mut volume = open(&mut disk);
        for _ in 0..70 {
            let name = volume.numbered(b"CALL", b"WAV");
            let mut file = volume.create(&mut disk, name).unwrap();
            volume.commit::<()>(&mut file, 0).unwrap();
            volume.sync(&mut disk).unwrap();
            made.push((name, file.index()));
        }
    }
    let volume = open(&mut disk);
    let listed: Vec<_> = listed(&mut disk, &volume)
        .iter()
        .skip(1)
        .map(|e| (e.name, e.index))
        .collect();
    assert_eq!(listed, made);
}

/// The free clusters as the card's FAT has them, and the first.
fn free_on_card(disk: &mut Memory, volume: &Volume) -> (u32, Option<u32>) {
    let mut fat = std::vec![[0; BLOCK_SIZE]; (volume.max / PER_BLOCK + 1) as usize];
    Disk::read(disk, volume.fat_start, &mut fat).unwrap();
    let free: Vec<u32> = (2..=volume.max)
        .filter(|&c| {
            let e = &fat.as_flattened()[c as usize * 4..][..4];
            u32::from_le_bytes([e[0], e[1], e[2], e[3]]) & ENTRY_MASK == FREE
        })
        .collect();
    (free.len() as u32, free.first().copied())
}

#[test]
fn a_count_with_files_changing_between_steps_is_right() {
    let mut disk = formatted();
    let mut volume = open(&mut disk);
    for _ in 0..3 {
        record(&mut disk, &mut volume, 100, 100);
    }
    let mut volume = open(&mut disk);
    let files = listed(&mut disk, &volume);
    let buf = &mut [[0; BLOCK_SIZE]; 1];
    assert!(!volume.count_free(&mut disk, buf).unwrap());
    assert!(volume.counting());
    // Taken where the count has yet to go; freed where it has been and
    // where it has yet to go; then part of that taken where it has been.
    record(&mut disk, &mut volume, 20, 20);
    volume.delete(&mut disk, files[0].index).unwrap();
    volume.delete(&mut disk, files[2].index).unwrap();
    record(&mut disk, &mut volume, 30, 30);
    let mut steps = 1;
    while !volume.count_free(&mut disk, buf).unwrap() {
        steps += 1;
    }
    assert!(!volume.counting());
    assert!(steps > 2);
    let (free, first) = free_on_card(&mut disk, &volume);
    assert_eq!(
        volume.free_bytes(),
        u64::from(free) * u64::from(volume.cluster_blocks()) * BLOCK_SIZE as u64
    );
    let name = volume.numbered(b"CALL", b"WAV");
    let mut file = volume.create(&mut disk, name).unwrap();
    let at = volume.allocate(&mut disk, &mut file).unwrap();
    assert_eq!(at, volume.cluster_start(first.unwrap()));
}

/// Makes `cluster`'s FAT entry point at itself, as a broken card might.
fn loop_cluster(disk: &mut Memory, volume: &Volume, cluster: u32) {
    for copy in 0..u64::from(FATS) {
        let block =
            volume.fat_start + copy * u64::from(volume.fat_blocks) + u64::from(cluster / PER_BLOCK);
        let mut b = [[0; BLOCK_SIZE]];
        Disk::read(disk, block, &mut b).unwrap();
        let at = (cluster % PER_BLOCK) as usize * 4;
        b[0][at..at + 4].copy_from_slice(&cluster.to_le_bytes());
        Disk::write(disk, block, &b).unwrap();
    }
}

#[test]
fn deleting_a_chain_that_loops_frees_its_clusters_once() {
    let mut disk = formatted();
    let mut volume = open(&mut disk);
    record(&mut disk, &mut volume, 1, 1);
    record(&mut disk, &mut volume, 1, 1);
    let files = listed(&mut disk, &volume);
    for f in &files {
        loop_cluster(&mut disk, &volume, f.first);
    }
    // Mounted after, so that nothing of the FAT is cached.
    let mut volume = open(&mut disk);
    let cluster = u64::from(volume.cluster_blocks()) * BLOCK_SIZE as u64;
    // One while the count is under way, where it has been.
    assert!(
        !volume
            .count_free(&mut disk, &mut [[0; BLOCK_SIZE]; 1])
            .unwrap()
    );
    volume.delete(&mut disk, files[0].index).unwrap();
    while !volume
        .count_free(&mut disk, &mut [[0; BLOCK_SIZE]; 8])
        .unwrap()
    {}
    let (free, _) = free_on_card(&mut disk, &volume);
    assert_eq!(volume.free_bytes(), u64::from(free) * cluster);
    // One after it.
    volume.delete(&mut disk, files[1].index).unwrap();
    let (free, _) = free_on_card(&mut disk, &volume);
    assert_eq!(volume.free_bytes(), u64::from(free) * cluster);
}
