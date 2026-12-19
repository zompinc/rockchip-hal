#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "test patterns and sizes, all small"
)]

extern crate std;

use super::*;
use crate::fat32::{
    partition,
    tests::{Memory, contents, formatted, names},
};
use std::{boxed::Box, vec::Vec};

/// A card that writes a step at a time: each write takes a few polls, and
/// nothing else may touch it meanwhile.
struct Card {
    memory: Memory,
    /// The write begun: where, how many blocks, polls left.
    active: Option<(u64, usize, u32)>,
    polls: u32,
    /// Reads so far, however many blocks each.
    reads: u32,
    /// Blocks written synchronously, not a step at a time.
    written: u32,
}

impl Disk for Card {
    type Error = ();

    fn blocks(&self) -> u64 {
        self.memory.blocks()
    }

    fn read(&mut self, start: u64, buf: &mut [Block]) -> Result<(), ()> {
        assert!(self.active.is_none(), "a read during a write");
        self.reads += 1;
        self.memory.read(start, buf)
    }

    fn write(&mut self, start: u64, buf: &[Block]) -> Result<(), ()> {
        assert!(self.active.is_none(), "a write during a write");
        self.written += buf.len() as u32;
        self.memory.write(start, buf)
    }
}

impl StreamDisk for Card {
    fn begin_write(&mut self, start: u64, count: usize) -> Result<(), ()> {
        assert!(self.active.is_none(), "a write over a write");
        self.active = Some((start, count, 3));
        Ok(())
    }

    fn poll_write(&mut self, data: &[Block]) -> Result<Progress, ()> {
        self.polls += 1;
        let (start, count, left) = self.active.as_mut().expect("a poll with no write");
        assert_eq!(data.len(), *count);
        if *left > 0 {
            *left -= 1;
            return Ok(Progress::Pending);
        }
        let start = *start;
        self.active = None;
        self.memory.write(start, data)?;
        Ok(Progress::Done)
    }
}

fn card() -> Card {
    Card {
        memory: formatted(),
        active: None,
        polls: 0,
        reads: 0,
        written: 0,
    }
}

fn recorder(card: &mut Card, ring_kib: usize) -> Recorder {
    let (start, _) = partition(card).unwrap().unwrap();
    let mut volume = Volume::open(card, start, b"CALL").unwrap();
    let ring = Box::leak(std::vec![[0u8; BLOCK_SIZE]; ring_kib * 2].into_boxed_slice());
    volume.seek_free(card, ring, || {}).unwrap();
    Recorder::new(volume, ring)
}

/// Frame `i`: a ramp on the left, its negative on the right.
fn frame(i: usize) -> (i16, i16) {
    let v = (i % 30_000) as i16;
    (v, -v)
}

/// Records `frames`, polling every `per_poll` frames, then stops and polls
/// to the end: the file's name and length.
fn record(card: &mut Card, rec: &mut Recorder, frames: usize, per_poll: usize) -> ([u8; 11], u32) {
    assert!(rec.start());
    for i in 0..frames {
        let (l, r) = frame(i);
        rec.push(l, r);
        if i % per_poll == 0 {
            assert!(matches!(
                rec.poll(card).unwrap(),
                Event::None | Event::Started { .. }
            ));
        }
    }
    rec.stop();
    for _ in 0..100_000 {
        if let Event::Saved { name, bytes, .. } = rec.poll(card).unwrap() {
            return (name, bytes);
        }
    }
    panic!("never saved");
}

/// The frames of a WAV file, checking its header.
fn frames(wav: &[u8]) -> Vec<(i16, i16)> {
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize,
        wav.len() - 8
    );
    assert_eq!(&wav[8..16], b"WAVEfmt ");
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 2, "channels");
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48_000);
    assert_eq!(&wav[36..40], b"data");
    let data = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
    assert_eq!(data, wav.len() - 44);
    wav[44..]
        .chunks(4)
        .map(|f| {
            (
                i16::from_le_bytes([f[0], f[1]]),
                i16::from_le_bytes([f[2], f[3]]),
            )
        })
        .collect()
}

#[test]
fn a_call_is_saved_as_a_wav_a_pc_reads() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    // 3 s: past two commits, and a last cluster that is not full.
    let (name, bytes) = record(&mut card, &mut rec, 3 * 48_000 + 123, 48);
    assert_eq!(&name, b"CALL0001WAV");
    assert_eq!(bytes as usize, 44 + 4 * (3 * 48_000 + 123));
    let wav = contents(&mut card.memory, "CALL0001.WAV");
    assert_eq!(wav.len(), bytes as usize);
    let got = frames(&wav);
    assert!(got.iter().enumerate().all(|(i, f)| *f == frame(i)));
    assert_eq!(rec.dropped(), 0);
}

#[test]
fn calls_follow_each_other() {
    let mut card = card();
    let mut rec = recorder(&mut card, 256);
    record(&mut card, &mut rec, 50_000, 10);
    record(&mut card, &mut rec, 60_000, 10);
    assert_eq!(names(&mut card.memory), ["CALL0001.WAV", "CALL0002.WAV"]);
    assert_eq!(
        frames(&contents(&mut card.memory, "CALL0002.WAV")).len(),
        60_000
    );
}

#[test]
fn a_call_cut_off_keeps_what_was_committed() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    assert!(rec.start());
    // 10 s, never stopped: as if the power went.
    for i in 0..10 * 48_000 {
        let (l, r) = frame(i);
        rec.push(l, r);
        if i % 48 == 0 {
            rec.poll(&mut card).unwrap();
        }
    }
    let wav = contents(&mut card.memory, "CALL0001.WAV");
    let got = frames(&wav);
    // All but the last second, less the cluster still being written.
    assert!(
        got.len() >= 9 * 48_000 - 32 * 1024 / 4,
        "{} frames",
        got.len()
    );
    assert!(got.iter().enumerate().all(|(i, f)| *f == frame(i)));
}

#[test]
fn a_full_buffer_drops_and_counts() {
    let mut card = card();
    let mut rec = recorder(&mut card, 32);
    assert!(rec.start());
    for i in 0..10_000 {
        let (l, r) = frame(i);
        rec.push(l, r);
    }
    // 32 KiB holds 8181 frames after the header.
    assert_eq!(rec.dropped(), 10_000 - (32 * 1024 - 44) / 4);
    rec.stop();
    while !matches!(rec.poll(&mut card).unwrap(), Event::Saved { .. }) {}
    assert!(!rec.busy());
}

#[test]
fn nothing_is_kept_when_not_recording() {
    let mut card = card();
    let mut rec = recorder(&mut card, 32);
    rec.push(1, 2);
    assert_eq!(rec.buffered(), 0);
    assert_eq!(rec.poll(&mut card).unwrap(), Event::None);
    assert_eq!(card.polls, 0);
}

#[test]
fn a_microphone_opened_for_a_moment_leaves_nothing() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    assert!(rec.start());
    for i in 0..47_000 {
        let (l, r) = frame(i);
        rec.push(l, r);
        assert_eq!(rec.poll(&mut card).unwrap(), Event::None);
    }
    rec.stop();
    assert_eq!(rec.poll(&mut card).unwrap(), Event::Discarded);
    assert!(!rec.busy());
    assert_eq!(card.polls, 0, "nothing written");
    // The next call is still the first file.
    let (name, _) = record(&mut card, &mut rec, 49_000, 10);
    assert_eq!(&name, b"CALL0001WAV");
    assert_eq!(names(&mut card.memory), ["CALL0001.WAV"]);
}

/// Every file the store lists.
fn listed(files: &mut Files<'_, Card>) -> Vec<Object> {
    let mut found = Vec::new();
    let mut after = 0;
    while let Some(o) = files.next(after).unwrap() {
        after = o.handle;
        found.push(o);
    }
    found
}

#[test]
fn mtp_lists_reads_and_deletes_the_calls() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    record(&mut card, &mut rec, 3 * 48_000, 48);
    let wav = contents(&mut card.memory, "CALL0002.WAV");
    let mut files = rec.files(&mut card);
    assert!(files.ready());
    let found = listed(&mut files);
    let listed_names: Vec<_> = found.iter().map(Object::name).collect();
    assert_eq!(listed_names, ["CALL0001.WAV", "CALL0002.WAV"]);
    assert_eq!(found[1].size as usize, wav.len());
    let mut back = Vec::new();
    let mut piece = [0; 4096];
    loop {
        let n = files
            .read(found[1].handle, back.len() as u32, &mut piece)
            .unwrap();
        if n == 0 {
            break;
        }
        back.extend_from_slice(&piece[..n]);
    }
    assert_eq!(back, wav);
    files.delete(found[0].handle).unwrap();
    assert_eq!(files.object(found[0].handle), Err(Failure::Gone));
    assert_eq!(listed(&mut files), [found[1]]);
    assert_eq!(names(&mut card.memory), ["CALL0002.WAV"]);
}

#[test]
fn mtp_waits_for_the_recordings_writes_and_deletes_after_the_call() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    assert!(rec.start());
    let mut seen_busy_card = false;
    for i in 0..3 * 48_000 {
        let (l, r) = frame(i);
        rec.push(l, r);
        if i % 48 == 0 {
            rec.poll(&mut card).unwrap();
            let mut files = rec.files(&mut card);
            assert!(files.can_transfer(), "copies go on during a call");
            if files.ready() {
                // Reading between the recording's writes leaves them be.
                let first = listed(&mut files)[0];
                let mut piece = [0; 1000];
                assert_eq!(files.read(first.handle, 0, &mut piece), Ok(1000));
                assert_eq!(files.delete(first.handle), Err(Failure::Busy));
            } else {
                seen_busy_card = true;
            }
        }
    }
    assert!(seen_busy_card);
    rec.stop();
    while !matches!(rec.poll(&mut card).unwrap(), Event::Saved { .. }) {}
    let frames = frames(&contents(&mut card.memory, "CALL0002.WAV"));
    assert!(frames.iter().enumerate().all(|(i, f)| *f == frame(i)));
    let mut files = rec.files(&mut card);
    assert!(files.can_transfer());
    let first = listed(&mut files)[0];
    assert_eq!(files.delete(first.handle), Ok(()));
}

#[test]
fn a_calls_events_name_its_mtp_handle() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    assert!(rec.start());
    let (mut started, mut saved) = (None, None);
    for i in 0..2 * 48_000 {
        let (l, r) = frame(i);
        rec.push(l, r);
        if let Event::Started { name, handle } = rec.poll(&mut card).unwrap() {
            started = Some((name, handle));
        }
    }
    rec.stop();
    while saved.is_none() {
        if let Event::Saved { name, handle, .. } = rec.poll(&mut card).unwrap() {
            saved = Some((name, handle));
        }
    }
    let mut files = rec.files(&mut card);
    let last = *listed(&mut files).last().unwrap();
    let expected = Some((*b"CALL0002WAV", last.handle));
    assert_eq!(started, expected);
    assert_eq!(saved, expected);
}

/// A card with `n` small files a PC made.
fn card_with_files(n: usize) -> Card {
    let mut card = card();
    {
        let fs = fatfs::FileSystem::new(
            crate::fat32::tests::Partition::new(&mut card.memory),
            fatfs::FsOptions::new(),
        )
        .unwrap();
        for i in 0..n {
            let mut f = fs
                .root_dir()
                .create_file(&std::format!("CALL{:04}.WAV", i + 1))
                .unwrap();
            std::io::Write::write_all(&mut f, &[1; 100]).unwrap();
        }
    }
    card
}

#[test]
fn a_listing_reads_each_directory_block_once() {
    let mut card = card_with_files(30);
    let mut rec = recorder(&mut card, 1024);
    card.reads = 0;
    let found = listed(&mut rec.files(&mut card));
    assert_eq!(found.len(), 30);
    // fatfs gave each a long name's entry too: the label and 60 entries,
    // then the end, in four of the root's blocks.
    let blocks = (found.last().unwrap().handle + 1).div_ceil(16);
    assert_eq!(blocks, 4);
    assert_eq!(card.reads, blocks);
}

#[test]
fn a_listing_after_a_call_has_it() {
    let mut card = card_with_files(3);
    let mut rec = recorder(&mut card, 1024);
    listed(&mut rec.files(&mut card));
    let (name, bytes) = record(&mut card, &mut rec, 2 * 48_000, 48);
    let found = listed(&mut rec.files(&mut card));
    let last = found.last().unwrap();
    assert_eq!((last.name(), last.size), ("CALL0004.WAV", bytes));
    assert_eq!(&name, b"CALL0004WAV");
}

fn content(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 253) as u8).collect()
}

/// Copies `bytes` in as `name` through MTP's store, `piece` at a time: the
/// file's handle.
fn copy_in(card: &mut Card, rec: &mut Recorder, name: &str, bytes: &[u8], piece: usize) -> u32 {
    let mut files = rec.files(card);
    let handle = files.create(name, bytes.len() as u32).unwrap();
    for chunk in bytes.chunks(piece) {
        files.write(handle, chunk).unwrap();
    }
    files.finish(handle).unwrap();
    handle
}

#[test]
fn a_file_copied_in_is_one_a_pc_reads() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    // Clusters and a part of one, in pieces that straddle them.
    let bytes = content(100_000);
    let handle = copy_in(&mut card, &mut rec, "update.bin", &bytes, 4093);
    assert_eq!(contents(&mut card.memory, "UPDATE.BIN"), bytes);
    let mut files = rec.files(&mut card);
    let o = files.object(handle).unwrap();
    assert_eq!((o.name(), o.size), ("UPDATE.BIN", 100_000));
    let mut back = std::vec![0; 100_000];
    assert_eq!(files.read(handle, 0, &mut back), Ok(100_000));
    assert_eq!(back, bytes);
    // An empty one, as Android makes first, and the next call after both.
    let empty = copy_in(&mut card, &mut rec, "NOTES.TXT", &[], 1);
    assert_eq!(rec.files(&mut card).object(empty).unwrap().size, 0);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    assert_eq!(
        names(&mut card.memory),
        ["CALL0001.WAV", "UPDATE.BIN", "NOTES.TXT", "CALL0002.WAV"]
    );
    assert_eq!(contents(&mut card.memory, "UPDATE.BIN"), bytes);
    let wav = contents(&mut card.memory, "CALL0002.WAV");
    assert!(frames(&wav).iter().enumerate().all(|(i, f)| *f == frame(i)));
}

#[test]
fn names_fat_cannot_keep_or_a_recording_could_get_are_refused() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    let mut files = rec.files(&mut card);
    for name in [
        "firmware-update.bin",
        "a.long",
        "two words.txt",
        ".bin",
        "call0001.wav",
        "CALL0002.WAV",
        "caf\u{e9}.txt",
    ] {
        assert_eq!(files.create(name, 1), Err(Failure::Refused), "{name}");
    }
    assert_eq!(files.create("big.bin", u32::MAX), Err(Failure::Full));
    assert!(files.create("call0001.txt", 1).is_ok());
    assert_eq!(files.create("CALL0001.TXT", 1), Err(Failure::Refused));
}

#[test]
fn no_files_are_copied_in_during_a_call() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    assert!(rec.start());
    for i in 0..48_000 * 2 {
        let (l, r) = frame(i);
        rec.push(l, r);
        if i % 48 == 0 {
            rec.poll(&mut card).unwrap();
            let mut files = rec.files(&mut card);
            if files.ready() {
                assert_eq!(files.create("A.BIN", 10), Err(Failure::Busy));
            }
        }
    }
}

#[test]
fn a_call_that_starts_during_a_copy_cuts_it_short() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    let cluster = rec.volume.cluster_blocks() as usize * BLOCK_SIZE;
    let bytes = content(10 * cluster);
    let mut files = rec.files(&mut card);
    let handle = files.create("UPDATE.BIN", bytes.len() as u32).unwrap();
    // Two clusters and a half: the half is lost.
    files.write(handle, &bytes[..cluster * 5 / 2]).unwrap();
    let (name, _) = record(&mut card, &mut rec, 2 * 48_000, 48);
    assert_eq!(&name, b"CALL0001WAV");
    let mut files = rec.files(&mut card);
    assert_eq!(files.write(handle, &bytes[..10]), Err(Failure::Gone));
    assert_eq!(files.finish(handle), Err(Failure::Gone));
    assert_eq!(
        contents(&mut card.memory, "UPDATE.BIN"),
        bytes[..2 * cluster]
    );
    let wav = contents(&mut card.memory, "CALL0001.WAV");
    assert!(frames(&wav).iter().enumerate().all(|(i, f)| *f == frame(i)));
}

#[test]
fn a_copy_the_host_never_finished_is_ended_by_the_next() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    let mut files = rec.files(&mut card);
    let first = files.create("A.BIN", 3000).unwrap();
    files.write(first, &content(3000)).unwrap();
    let second = files.create("B.BIN", 10).unwrap();
    assert_eq!(files.write(first, &[1]), Err(Failure::Gone));
    files.write(second, &content(10)).unwrap();
    files.finish(second).unwrap();
    assert_eq!(contents(&mut card.memory, "A.BIN"), content(3000));
    assert_eq!(contents(&mut card.memory, "B.BIN"), content(10));
}

#[test]
fn a_delete_during_a_copy_brings_nothing_back() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    let mut files = rec.files(&mut card);
    let call = files.next(0).unwrap().unwrap().handle;
    // Announced, in the same directory block as the call, and not ended.
    files.create("A.BIN", 0).unwrap();
    files.delete(call).unwrap();
    copy_in(
        &mut card,
        &mut rec,
        "C.BIN",
        &std::vec![0xAB; 200_000],
        4096,
    );
    assert_eq!(names(&mut card.memory), ["A.BIN", "C.BIN"]);
}

#[test]
fn a_delete_during_a_copy_leaves_the_next_call_whole() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    let mut files = rec.files(&mut card);
    let call = files.next(0).unwrap().unwrap().handle;
    files.create("A.BIN", 0).unwrap();
    files.delete(call).unwrap();
    record(&mut card, &mut rec, 2 * 48_000, 48);
    assert_eq!(names(&mut card.memory), ["A.BIN", "CALL0002.WAV"]);
    copy_in(
        &mut card,
        &mut rec,
        "C.BIN",
        &std::vec![0xAB; 400_000],
        4096,
    );
    let wav = contents(&mut card.memory, "CALL0002.WAV");
    assert!(frames(&wav).iter().enumerate().all(|(i, f)| *f == frame(i)));
}

#[test]
fn a_copy_of_many_clusters_is_kept_whole() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    let bytes = content(8 << 20);
    copy_in(&mut card, &mut rec, "BIG.BIN", &bytes, 4096);
    copy_in(&mut card, &mut rec, "SMALL.BIN", &content(10), 4096);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    assert_eq!(
        names(&mut card.memory),
        ["BIG.BIN", "SMALL.BIN", "CALL0001.WAV"]
    );
    assert_eq!(contents(&mut card.memory, "BIG.BIN"), bytes);
}

#[test]
fn a_call_during_a_copy_of_many_clusters_is_recorded() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    let cluster = rec.volume.cluster_blocks() as usize * BLOCK_SIZE;
    let bytes = content(3 << 20);
    let mut files = rec.files(&mut card);
    let handle = files.create("UPDATE.BIN", bytes.len() as u32).unwrap();
    for chunk in bytes.chunks(4096) {
        files.write(handle, chunk).unwrap();
    }
    record(&mut card, &mut rec, 2 * 48_000, 48);
    let wav = contents(&mut card.memory, "CALL0001.WAV");
    assert!(frames(&wav).iter().enumerate().all(|(i, f)| *f == frame(i)));
    let kept = bytes.len() / cluster * cluster;
    assert_eq!(contents(&mut card.memory, "UPDATE.BIN"), bytes[..kept]);
}

#[test]
fn data_past_the_size_announced_is_refused() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    let mut files = rec.files(&mut card);
    let handle = files.create("A.BIN", 10).unwrap();
    files.write(handle, &content(10)).unwrap();
    assert_eq!(files.write(handle, &[1]), Err(Failure::Refused));
    assert_eq!(contents(&mut card.memory, "A.BIN"), content(10));
}

#[test]
fn copies_leave_room_for_calls() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    let mut files = rec.files(&mut card);
    let free = files.space().1;
    let over = u32::try_from(free - free / 16).unwrap();
    assert_eq!(files.create("A.BIN", over), Err(Failure::Full));
}

#[test]
fn empty_files_do_not_fill_the_directory() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    for n in 0..600 {
        let mut files = rec.files(&mut card);
        let handle = files.create(&std::format!("F{n}.BIN"), 0).unwrap();
        files.finish(handle).unwrap();
    }
    record(&mut card, &mut rec, 2 * 48_000, 48);
    let names = names(&mut card.memory);
    assert_eq!(names.len(), 601);
    assert_eq!(names[600], "CALL0001.WAV");
}

#[test]
fn names_folders_or_devices_have_are_refused() {
    let mut card = card();
    {
        let fs = fatfs::FileSystem::new(
            crate::fat32::tests::Partition::new(&mut card.memory),
            fatfs::FsOptions::new(),
        )
        .unwrap();
        fs.root_dir()
            .create_dir("System Volume Information")
            .unwrap();
    }
    let mut rec = recorder(&mut card, 1024);
    let mut files = rec.files(&mut card);
    for name in [
        "SYSTEM~1",
        "con",
        "NUL.TXT",
        "aux.bin",
        "prn",
        "com1.txt",
        "LPT9",
        "COM0",
        "lpt0",
        "CONIN$",
        "conout$.txt",
    ] {
        assert_eq!(files.create(name, 1), Err(Failure::Refused), "{name}");
    }
    assert!(files.create("CONSOLE.TXT", 1).is_ok());
}

#[test]
fn the_reserve_holds_on_a_card_with_holes() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    let cluster = u64::from(rec.volume.cluster_blocks()) * BLOCK_SIZE as u64;
    let hole = copy_in(
        &mut card,
        &mut rec,
        "X.BIN",
        &content(cluster as usize),
        4096,
    );
    let (size, free) = rec.files(&mut card).space();
    let reserve = size / 8;
    let fill = (free - reserve - 4 * cluster) as usize;
    copy_in(&mut card, &mut rec, "Y.BIN", &std::vec![7; fill], 65536);
    let mut files = rec.files(&mut card);
    let before = files.space().1;
    files.delete(hole).unwrap();
    assert_eq!(files.space().1, before + cluster);
    let over = (before + cluster - reserve + cluster) as u32;
    assert_eq!(files.create("Z.BIN", over), Err(Failure::Full));
}

#[test]
fn the_root_grows_between_calls() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    let per_cluster = rec.volume.cluster_blocks() * 16;
    // Empty files until the next call's entry is the last of the root,
    // which mounting gave a second cluster.
    let mut n = 0;
    while rec
        .volume
        .free_entry_index()
        .is_some_and(|i| i != 2 * per_cluster - 1)
    {
        let mut files = rec.files(&mut card);
        let handle = files.create(&std::format!("F{n}.BIN"), 0).unwrap();
        files.finish(handle).unwrap();
        n += 1;
    }
    record(&mut card, &mut rec, 2 * 48_000, 48);
    assert!(rec.start());
    for i in 0..2 * 48_000 {
        let (l, r) = frame(i);
        rec.push(l, r);
        if i % 48 == 0 {
            let before = card.written;
            rec.poll(&mut card).unwrap();
            let wrote = card.written - before;
            assert!(wrote <= 1, "a poll wrote {wrote} blocks");
        }
    }
}

/// A recorder that has yet to count the free space, as the bridge makes it.
fn uncounted(card: &mut Card) -> Recorder {
    let (start, _) = partition(card).unwrap().unwrap();
    let volume = Volume::open(card, start, b"CALL").unwrap();
    let ring = Box::leak(std::vec![[0u8; BLOCK_SIZE]; 2048].into_boxed_slice());
    Recorder::new(volume, ring)
}

/// Polls until the count ends: the free space it found.
fn count(card: &mut Card, rec: &mut Recorder) -> u64 {
    for _ in 0..1000 {
        let reads = card.reads;
        let event = rec.poll(card).unwrap();
        // A step at a time.
        assert!(card.reads - reads <= 1);
        if let Event::Counted { free } = event {
            return free;
        }
    }
    panic!("the count never ended");
}

#[test]
fn copies_wait_for_the_free_space_count() {
    let mut card = card();
    let mut rec = uncounted(&mut card);
    assert_eq!(rec.files(&mut card).create("A.BIN", 10), Err(Failure::Busy));
    let free = count(&mut card, &mut rec);
    let mut counted = recorder(&mut card, 1024);
    assert_eq!(free, counted.files(&mut card).space().1);
    copy_in(&mut card, &mut rec, "A.BIN", &content(10), 10);
    assert_eq!(rec.poll(&mut card), Ok(Event::None));
}

#[test]
fn a_call_during_the_count_leaves_it_right() {
    let mut card = card();
    let mut rec = recorder(&mut card, 1024);
    let hole = copy_in(&mut card, &mut rec, "X.BIN", &content(100_000), 4096);
    record(&mut card, &mut rec, 2 * 48_000, 48);
    rec.files(&mut card).delete(hole).unwrap();
    let mut rec = uncounted(&mut card);
    rec.poll(&mut card).unwrap();
    assert!(rec.volume.counting());
    // Two calls: the first takes the space freed where the count has
    // been, the second space after it.
    record(&mut card, &mut rec, 2 * 48_000, 48);
    record(&mut card, &mut rec, 4 * 48_000, 48);
    let free = count(&mut card, &mut rec);
    let mut counted = recorder(&mut card, 1024);
    assert_eq!(free, counted.files(&mut card).space().1);
}
