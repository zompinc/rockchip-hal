//! Recording stereo audio to WAV files on the SD card, without ever making
//! the caller wait on the card.
//!
//! The caller hands over samples as they come ([`Recorder::push`]) and calls
//! [`Recorder::poll`] between its other work. Samples go into a buffer; once
//! a cluster's worth is there, it is written from the buffer to the file's
//! next cluster a step at a time ([`StreamDisk::poll_write`]), each poll
//! holding the caller well under a millisecond. Every [`COMMIT_BYTES`] the
//! WAV header, the FAT and the directory entry are brought up to date
//! through the same queue ([`crate::fat32::Volume::commit`]), so a power cut
//! loses only the audio since. The buffer covers what the card takes to
//! write a cluster and to finish programming, which can be hundreds of
//! milliseconds; when it overflows, samples are dropped and counted.
//!
//! A file is made only once a second of audio is buffered: a microphone
//! opened and closed again at once, as a host does when it probes, leaves
//! nothing on the card.
//!
//! The WAV format is 48 kHz, 16 bits, two channels.
//!
//! Between calls, MTP can also copy files onto the card ([`Files`]): they
//! go a cluster at a time through the same buffer, idle then. A call that
//! starts during a copy cuts it short.

use core::fmt;

use crate::{
    fat32::{self, Cursor, Disk, Entry, File, Volume},
    mtp::{Failure, Object, Store},
    sd::{BLOCK_SIZE, Block, Progress},
};

/// The sample rate.
pub const RATE: u32 = 48_000;
/// Bytes a frame: two 16-bit samples.
const FRAME: usize = 4;
/// The header's bytes, before the samples.
const HEADER: usize = 44;
/// How often a file is brought up to date on the card while it grows: a
/// second of audio, so a power cut loses no more. Each commit writes the
/// header, the FAT and the directory entry, a few blocks a second.
#[expect(clippy::cast_possible_truncation, reason = "4")]
pub const COMMIT_BYTES: u32 = RATE * FRAME as u32;
/// The largest cluster this writes a cluster at a time, in blocks: 32 KiB,
/// what a stream may hold ([`crate::sd::MAX_STREAM_BLOCKS`] is more).
const MAX_CLUSTER: usize = 64;
/// What makes a file: a second of audio, after the header.
const MIN_BYTES: usize = HEADER + RATE as usize * FRAME;
/// The name's prefix and extension.
const PREFIX: &[u8; 4] = b"CALL";
const EXT: &[u8; 3] = b"WAV";
/// Room a copy leaves free for calls: an eighth of the card, at most
/// 512 MiB, about 45 minutes.
const RESERVE: u64 = 512 << 20;

/// FAT blocks a step of the free-space count reads: 32 KiB, a few
/// milliseconds of the card.
const COUNT_BLOCKS: usize = 64;

/// A [`Disk`] that also writes a step at a time, as [`crate::sd::Card`]
/// does.
pub trait StreamDisk: Disk {
    /// Begins writing `count` blocks at block `start`.
    ///
    /// # Errors
    ///
    /// The device's.
    fn begin_write(&mut self, start: u64, count: usize) -> Result<(), Self::Error>;

    /// Moves the begun write along; `data` is the same blocks each call.
    ///
    /// # Errors
    ///
    /// The device's.
    fn poll_write(&mut self, data: &[Block]) -> Result<Progress, Self::Error>;
}

impl<B: crate::sd::Bus> StreamDisk for crate::sd::Card<B> {
    fn begin_write(&mut self, start: u64, count: usize) -> Result<(), Self::Error> {
        crate::sd::Card::begin_write(self, start, count)
    }

    fn poll_write(&mut self, data: &[Block]) -> Result<Progress, Self::Error> {
        crate::sd::Card::poll_write(self, data)
    }
}

/// What [`Recorder::poll`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Nothing to say.
    None,
    /// A second of audio is in: its file is made.
    Started {
        /// Its 8.3 name, space padded.
        name: [u8; 11],
        /// Its handle, as [`Files`] gives it to MTP.
        handle: u32,
    },
    /// Stopped within a second: nothing was kept.
    Discarded,
    /// The free space is counted, between calls, and copies may start.
    Counted {
        /// The free space in bytes.
        free: u64,
    },
    /// A file is complete on the card.
    Saved {
        /// Its 8.3 name, space padded.
        name: [u8; 11],
        /// Its length in bytes.
        bytes: u32,
        /// Its handle, as [`Files`] gives it to MTP.
        handle: u32,
    },
}

/// What can go wrong; recording stops.
pub type Error<E> = fat32::Error<E>;

/// The write in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    /// Bytes from the buffer's head, a cluster at most.
    Data(usize),
    /// One block of the volume's metadata, or the header.
    Meta,
}

/// A file MTP is copying onto the card.
#[derive(Clone, Copy)]
struct Upload {
    file: File,
    /// The size the host announced: no more is taken.
    size: u32,
    /// Bytes on the card, and bytes waiting in the buffer's first cluster.
    written: u32,
    staged: usize,
}

/// Where a file's data has got to.
#[derive(Clone, Copy)]
struct Recording {
    name: [u8; 11],
    /// Made once [`MIN_BYTES`] are buffered.
    file: Option<File>,
    /// The first block's contents: the header, then samples.
    first: Option<(u64, Block)>,
    /// Bytes on the card, header included.
    written: u32,
    /// `written` at the last commit.
    committed: u32,
    /// Stop once everything buffered is written.
    closing: bool,
}

/// The recorder: a volume, a buffer and at most one file.
pub struct Recorder {
    volume: Volume,
    ring: &'static mut [Block],
    /// The ring's oldest byte, and how many it holds, those being written
    /// included. The head is on a cluster boundary while a file grows.
    head: usize,
    len: usize,
    meta: Block,
    job: Option<Job>,
    recording: Option<Recording>,
    dropped: u32,
    /// The file MTP last read, and where in its clusters it got to.
    reading: Option<Entry>,
    cursor: Cursor,
    /// The last block MTP read on its own, until a write: listing the
    /// files walks the root directory an entry at a time.
    kept: Option<(u64, Block)>,
    /// The file MTP is copying onto the card, between calls.
    upload: Option<Upload>,
    /// A copy ended since [`Recorder::take_copied`] last looked.
    copied: bool,
}

impl fmt::Debug for Recorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recorder")
            .field("buffered", &self.len)
            .field("dropped", &self.dropped)
            .finish_non_exhaustive()
    }
}

/// The WAV header for `data` bytes of samples.
fn header(data: u32) -> [u8; HEADER] {
    let mut h = [0u8; HEADER];
    let mut put = |at: usize, bytes: &[u8]| h[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, b"RIFF");
    put(4, &(36 + data).to_le_bytes());
    put(8, b"WAVEfmt ");
    put(16, &16u32.to_le_bytes());
    put(20, &1u16.to_le_bytes()); // PCM
    put(22, &2u16.to_le_bytes()); // channels
    put(24, &RATE.to_le_bytes());
    #[expect(clippy::cast_possible_truncation, reason = "4")]
    let frame = FRAME as u16;
    put(28, &(RATE * u32::from(frame)).to_le_bytes());
    put(32, &frame.to_le_bytes());
    put(34, &16u16.to_le_bytes());
    put(36, b"data");
    put(40, &data.to_le_bytes());
    h
}

impl Recorder {
    /// A recorder on `volume`, buffering in `ring`, a whole number of
    /// clusters (1 MiB holds 5.5 s).
    ///
    /// # Panics
    ///
    /// If the volume's clusters are larger than 32 KiB, or `ring` is not a
    /// whole number of them.
    #[must_use]
    pub fn new(volume: Volume, ring: &'static mut [Block]) -> Self {
        let cluster = volume.cluster_blocks() as usize;
        assert!(
            cluster <= MAX_CLUSTER && !ring.is_empty() && ring.len().is_multiple_of(cluster),
            "clusters up to 32 KiB, and a buffer of whole ones"
        );
        Self {
            volume,
            ring,
            head: 0,
            len: 0,
            meta: [0; BLOCK_SIZE],
            job: None,
            recording: None,
            dropped: 0,
            reading: None,
            cursor: Cursor::default(),
            kept: None,
            upload: None,
            copied: false,
        }
    }

    /// The card's files, for MTP to list, send and delete, between the
    /// recording's writes.
    pub fn files<'a, D: Disk>(&'a mut self, disk: &'a mut D) -> Files<'a, D> {
        Files {
            recorder: self,
            disk,
        }
    }

    /// Whether the free space is still being counted, a step each poll
    /// between calls.
    #[must_use]
    pub fn counting(&self) -> bool {
        self.volume.counting()
    }

    /// Whether a copy onto the card has ended since the last call: an
    /// update may have come.
    pub fn take_copied(&mut self) -> bool {
        core::mem::take(&mut self.copied)
    }

    /// Whether a file is open, or still being finished.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.recording.is_some()
    }

    /// Whether a file is open for samples.
    #[must_use]
    pub fn recording(&self) -> bool {
        self.recording.is_some_and(|r| !r.closing)
    }

    /// Frames dropped because the buffer was full.
    #[must_use]
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Bytes waiting in the buffer.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.len
    }

    /// Starts taking samples for the next file, `CALLnnnn.WAV`, which is
    /// made once a second of them is in ([`Event::Started`]). Does nothing,
    /// and says false, while the last file is still being finished.
    pub fn start(&mut self) -> bool {
        if self.recording.is_some() || self.job.is_some() {
            return false;
        }
        // A copy under way stops here, with what is on the card
        // ([`Recorder::step`] commits it): the buffer is the call's now.
        if let Some(u) = self.upload.as_mut() {
            u.staged = 0;
        }
        self.head = 0;
        self.len = 0;
        // Sizes come at commit.
        self.put(&header(0));
        self.recording = Some(Recording {
            name: [b' '; 11],
            file: None,
            first: None,
            written: 0,
            committed: 0,
            closing: false,
        });
        true
    }

    /// Adds a frame to the open file: `left`, then `right`.
    pub fn push(&mut self, left: i16, right: i16) {
        if !self.recording() {
            return;
        }
        if self.capacity() - self.len < FRAME {
            self.dropped += 1;
            return;
        }
        let [l0, l1] = left.to_le_bytes();
        let [r0, r1] = right.to_le_bytes();
        self.put(&[l0, l1, r0, r1]);
    }

    /// Ends the open file once what is buffered is on the card.
    pub fn stop(&mut self) {
        if let Some(r) = self.recording.as_mut() {
            r.closing = true;
        }
    }

    fn capacity(&self) -> usize {
        self.ring.len() * BLOCK_SIZE
    }

    fn put(&mut self, bytes: &[u8]) {
        let capacity = self.capacity();
        let flat = self.ring.as_flattened_mut();
        for &b in bytes {
            flat[(self.head + self.len) % capacity] = b;
            self.len += 1;
        }
    }

    /// The `n` bytes at the head, as whole blocks. A cluster never wraps.
    fn head_blocks(&self, n: usize) -> &[Block] {
        let first = self.head / BLOCK_SIZE;
        &self.ring[first..first + n.div_ceil(BLOCK_SIZE)]
    }

    /// Moves the card's work along, starting the next write when one ends:
    /// never waits on the card, though starting a cluster may read a FAT
    /// block.
    ///
    /// # Errors
    ///
    /// The device's error, or the volume's ([`fat32::Error::Full`]); the
    /// file is abandoned, with what was last committed.
    pub fn poll<D: StreamDisk>(&mut self, disk: &mut D) -> Result<Event, Error<D::Error>> {
        let result = self.step(disk);
        if result.is_err() {
            self.recording = None;
            self.job = None;
            while self.volume.take_write().is_some() {}
        }
        result
    }

    /// Between calls, with the ring idle: a step of the free space count.
    fn idle<D: StreamDisk>(&mut self, disk: &mut D) -> Result<Event, Error<D::Error>> {
        if self.upload.is_none() && self.volume.counting() {
            let n = self.ring.len().min(COUNT_BLOCKS);
            if self.volume.count_free(disk, &mut self.ring[..n])? {
                return Ok(Event::Counted {
                    free: self.volume.free_bytes(),
                });
            }
        }
        Ok(Event::None)
    }

    fn step<D: StreamDisk>(&mut self, disk: &mut D) -> Result<Event, Error<D::Error>> {
        if let Some(job) = self.job {
            let blocks = match job {
                Job::Data(n) => self.head_blocks(n),
                Job::Meta => core::slice::from_ref(&self.meta),
            };
            if disk.poll_write(blocks)? == Progress::Pending {
                return Ok(Event::None);
            }
            self.job = None;
            if let Job::Data(n) = job {
                self.head = (self.head + n) % self.capacity();
                self.len -= n;
            }
        }
        let Some(mut r) = self.recording else {
            return self.idle(disk);
        };
        if let Some(mut u) = self.upload.take() {
            // A copy cut short by the call: its size so far.
            self.volume.commit::<D::Error>(&mut u.file, u.written)?;
        }
        // Metadata first, as the volume queued it.
        if let Some(w) = self.volume.take_write() {
            self.meta = w.data;
            self.kept = None;
            disk.begin_write(w.block, 1)?;
            self.job = Some(Job::Meta);
            return Ok(Event::None);
        }
        let Some(mut file) = r.file else {
            // No file yet: one once there is a second of audio, none if it
            // stops before. Making it reads the card, idle now.
            if r.closing && self.len < MIN_BYTES.min(self.capacity()) {
                self.recording = None;
                self.len = 0;
                return Ok(Event::Discarded);
            }
            if self.len < MIN_BYTES.min(self.capacity()) {
                return Ok(Event::None);
            }
            r.name = self.volume.numbered(PREFIX, EXT);
            let file = self.volume.create(disk, r.name)?;
            r.file = Some(file);
            self.recording = Some(r);
            return Ok(Event::Started {
                name: r.name,
                handle: file.index() + 1,
            });
        };
        let per_cluster = self.volume.cluster_blocks() as usize;
        let cluster = per_cluster * BLOCK_SIZE;
        let finishing = r.closing && self.len < cluster;
        if self.len >= cluster || (finishing && self.len > 0) {
            let n = self.len.min(cluster);
            let at = self.volume.allocate(disk, &mut file)?;
            r.file = Some(file);
            // The last block's tail is free space: zero it, not old audio.
            let end = self.head + n;
            self.ring.as_flattened_mut()[end..end.next_multiple_of(BLOCK_SIZE)].fill(0);
            if r.first.is_none() {
                r.first = Some((at, self.head_blocks(n)[0]));
            }
            self.kept = None;
            disk.begin_write(at, n.div_ceil(BLOCK_SIZE))?;
            self.job = Some(Job::Data(n));
            #[expect(clippy::cast_possible_truncation, reason = "at most 32 KiB")]
            {
                r.written += n as u32;
            }
            self.recording = Some(r);
            return Ok(Event::None);
        }
        let due =
            r.written - r.committed >= COMMIT_BYTES || (finishing && r.written != r.committed);
        if due && let Some((block, mut first)) = r.first {
            #[expect(clippy::cast_possible_truncation, reason = "44")]
            let data = r.written.saturating_sub(HEADER as u32);
            first[..HEADER].copy_from_slice(&header(data));
            self.volume.commit::<D::Error>(&mut file, r.written)?;
            r.file = Some(file);
            r.committed = r.written;
            self.meta = first;
            self.kept = None;
            disk.begin_write(block, 1)?;
            self.job = Some(Job::Meta);
            self.recording = Some(r);
            return Ok(Event::None);
        }
        if finishing {
            self.recording = None;
            // The next call's entry, made now rather than during it. A
            // directory that cannot grow says so at the next file.
            self.volume.make_room(disk).ok();
            return Ok(Event::Saved {
                name: r.name,
                bytes: r.written,
                handle: file.index() + 1,
            });
        }
        Ok(Event::None)
    }
}

/// The card's files as MTP offers them: those in the root directory, each
/// with its entry's place there, plus one, as its handle. The card is read
/// only while no write of the recording is under way. While a call is
/// recorded, files are listed and sent, but neither deleted nor copied in.
///
/// A file copied in is written as it comes, a cluster at a time and
/// without waiting on the recording's queue, as no call is waiting: its
/// name must be one FAT keeps as it is (8.3, with no long name), and not
/// one a recording could get.
pub struct Files<'a, D> {
    recorder: &'a mut Recorder,
    disk: &'a mut D,
}

impl<D> fmt::Debug for Files<'_, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Files").finish_non_exhaustive()
    }
}

/// An entry as MTP shows it.
fn object(entry: &Entry) -> Object {
    let mut name = [0; 12];
    let base = entry.name[..8].trim_ascii_end();
    let ext = entry.name[8..].trim_ascii_end();
    name[..base.len()].copy_from_slice(base);
    let mut len = base.len();
    if !ext.is_empty() {
        name[len] = b'.';
        name[len + 1..len + 1 + ext.len()].copy_from_slice(ext);
        len += 1 + ext.len();
    }
    #[expect(clippy::cast_possible_truncation, reason = "at most 12")]
    Object {
        handle: entry.index + 1,
        name,
        name_len: len as u8,
        size: entry.size,
        modified: entry.modified,
    }
}

const fn failure<E>(e: &Error<E>) -> Failure {
    match e {
        fat32::Error::NotFound => Failure::Gone,
        fat32::Error::Full | fat32::Error::DirectoryFull => Failure::Full,
        _ => Failure::Io,
    }
}

/// `name` as an 8.3 entry's name, upper case, space padded: `None` when
/// FAT would need a long name for it, a recording could get it, or it is
/// a device's on Windows (`CON`, `COM1` and the like), which a PC could
/// not open.
fn short_name(name: &str) -> Option<[u8; 11]> {
    const ALLOWED: &[u8] = b"!#$%&'()-@^_`{}~";
    let (base, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let fits = (1..=8).contains(&base.len()) && ext.len() <= 3;
    let ok = |b: &u8| b.is_ascii_alphanumeric() || ALLOWED.contains(b);
    if !fits || !base.bytes().chain(ext.bytes()).all(|b| ok(&b)) {
        return None;
    }
    let mut out = [b' '; 11];
    for (o, b) in out.iter_mut().zip(base.bytes()) {
        *o = b.to_ascii_uppercase();
    }
    for (o, b) in out[8..].iter_mut().zip(ext.bytes()) {
        *o = b.to_ascii_uppercase();
    }
    let numbered = out[..4] == *PREFIX && out[4..8].iter().all(u8::is_ascii_digit);
    let base = out[..8].trim_ascii_end();
    let device = matches!(
        base,
        b"CON" | b"PRN" | b"AUX" | b"NUL" | b"CONIN$" | b"CONOUT$"
    ) || (base.len() == 4
        && (base.starts_with(b"COM") || base.starts_with(b"LPT"))
        && base[3].is_ascii_digit());
    (!(device || numbered && out[8..] == *EXT)).then_some(out)
}

/// The card as MTP reads it: a block read on its own is kept, and given
/// again until something is written.
struct Keeping<'a, D> {
    disk: &'a mut D,
    kept: &'a mut Option<(u64, Block)>,
}

impl<D: Disk> Disk for Keeping<'_, D> {
    type Error = D::Error;

    fn blocks(&self) -> u64 {
        self.disk.blocks()
    }

    fn read(&mut self, start: u64, buf: &mut [Block]) -> Result<(), Self::Error> {
        if let ([block], Some((at, kept))) = (&mut *buf, self.kept.as_ref())
            && *at == start
        {
            *block = *kept;
            return Ok(());
        }
        self.disk.read(start, buf)?;
        if let [block] = buf {
            *self.kept = Some((start, *block));
        }
        Ok(())
    }

    fn write(&mut self, start: u64, buf: &[Block]) -> Result<(), Self::Error> {
        *self.kept = None;
        self.disk.write(start, buf)
    }
}

impl<D: Disk> Files<'_, D> {
    /// The file named `name`, if there is one: reads the directory once,
    /// calling `tick` after each block (for a watchdog).
    ///
    /// # Errors
    ///
    /// The card's failure.
    pub fn find(&mut self, name: &str, tick: impl FnMut()) -> Result<Option<Object>, Failure> {
        let Some(name) = short_name(name) else {
            return Ok(None);
        };
        let r = &mut *self.recorder;
        let mut disk = Keeping {
            disk: &mut *self.disk,
            kept: &mut r.kept,
        };
        r.volume
            .find(&mut disk, &name, tick)
            .map(|e| e.as_ref().map(object))
            .map_err(|e| failure(&e))
    }

    /// Whether an entry in the root, a folder's or the label's too, has
    /// `name`.
    fn exists(&mut self, name: &[u8; 11]) -> Result<bool, Failure> {
        let r = &mut *self.recorder;
        let mut disk = Keeping {
            disk: &mut *self.disk,
            kept: &mut r.kept,
        };
        r.volume
            .name_taken(&mut disk, name)
            .map_err(|e| failure(&e))
    }

    /// Writes the copy's staged bytes to a new cluster of its file. The
    /// volume's queue is empty after, so a commit always has room: the
    /// one that ends the copy, or the one a call makes as it starts.
    fn flush_upload(&mut self, u: &mut Upload) -> Result<(), Error<D::Error>> {
        if u.staged == 0 {
            return Ok(());
        }
        let r = &mut *self.recorder;
        r.kept = None;
        let at = r.volume.allocate(self.disk, &mut u.file)?;
        r.volume.sync(self.disk)?;
        let flat = r.ring.as_flattened_mut();
        flat[u.staged..u.staged.next_multiple_of(BLOCK_SIZE)].fill(0);
        let blocks = u.staged.div_ceil(BLOCK_SIZE);
        self.disk.write(at, &r.ring[..blocks])?;
        #[expect(clippy::cast_possible_truncation, reason = "at most 32 KiB")]
        {
            u.written += u.staged as u32;
        }
        u.staged = 0;
        Ok(())
    }

    /// The copy with `handle`, taken out while it is worked on.
    fn upload(&mut self, handle: u32) -> Result<Upload, Failure> {
        match self.recorder.upload {
            Some(u) if u.file.index() + 1 == handle && !self.recorder.busy() => {
                self.recorder.upload = None;
                Ok(u)
            }
            _ => Err(Failure::Gone),
        }
    }

    /// Ends the copy `u`: its last bytes, its size and its FAT on the card.
    /// Should the last bytes not fit, what is on the card is kept, and the
    /// error said after.
    fn end_upload(&mut self, mut u: Upload) -> Result<(), Error<D::Error>> {
        let flushed = self.flush_upload(&mut u);
        u.staged = 0;
        let r = &mut *self.recorder;
        r.kept = None;
        r.volume.sync(self.disk)?;
        r.volume.commit::<D::Error>(&mut u.file, u.written)?;
        r.volume.sync(self.disk)?;
        flushed
    }

    fn entry(&mut self, handle: u32) -> Result<Entry, Failure> {
        let index = handle.checked_sub(1).ok_or(Failure::Gone)?;
        let r = &mut *self.recorder;
        let mut disk = Keeping {
            disk: &mut *self.disk,
            kept: &mut r.kept,
        };
        match r.volume.file(&mut disk, index) {
            Ok(Some(entry)) => Ok(entry),
            Ok(None) => Err(Failure::Gone),
            Err(e) => Err(failure(&e)),
        }
    }
}

impl<D: Disk> Store for Files<'_, D> {
    fn ready(&mut self) -> bool {
        self.recorder.job.is_none()
    }

    /// Copies go on during a call: each read waits for the recording's
    /// write to finish, and the host side's isochronous queues ride out
    /// the read.
    fn can_transfer(&mut self) -> bool {
        true
    }

    fn space(&mut self) -> (u64, u64) {
        let volume = &self.recorder.volume;
        (volume.size_bytes(), volume.free_bytes())
    }

    fn next(&mut self, after: u32) -> Result<Option<Object>, Failure> {
        let r = &mut *self.recorder;
        let mut disk = Keeping {
            disk: &mut *self.disk,
            kept: &mut r.kept,
        };
        match r.volume.file_from(&mut disk, after) {
            Ok(entry) => Ok(entry.as_ref().map(object)),
            Err(e) => Err(failure(&e)),
        }
    }

    fn object(&mut self, handle: u32) -> Result<Object, Failure> {
        self.entry(handle).map(|e| object(&e))
    }

    fn read(&mut self, handle: u32, offset: u32, out: &mut [u8]) -> Result<usize, Failure> {
        // The entry from the last read, unless this one goes past it: a
        // recording grows.
        let end = u64::from(offset) + out.len() as u64;
        let entry = match self.recorder.reading {
            Some(e) if e.index + 1 == handle && end <= u64::from(e.size) => e,
            _ => self.entry(handle)?,
        };
        self.recorder.reading = Some(entry);
        let recorder = &mut *self.recorder;
        recorder
            .volume
            .read(self.disk, &entry, &mut recorder.cursor, offset, out)
            .map_err(|e| failure(&e))
    }

    fn delete(&mut self, handle: u32) -> Result<(), Failure> {
        self.entry(handle)?;
        if self.recorder.busy() {
            return Err(Failure::Busy);
        }
        if let Some(u) = self.recorder.upload.take() {
            // Its commit writes its directory block whole: first, so it
            // does not bring the deleted entry back.
            self.end_upload(u).map_err(|e| failure(&e))?;
        }
        self.recorder.reading = None;
        self.recorder.kept = None;
        self.recorder
            .volume
            .delete(self.disk, handle - 1)
            .map_err(|e| failure(&e))
    }

    fn create(&mut self, name: &str, size: u32) -> Result<u32, Failure> {
        // Until the free space is counted, the reserve for calls is a guess.
        if self.recorder.busy() || self.recorder.job.is_some() || self.recorder.volume.counting() {
            return Err(Failure::Busy);
        }
        if let Some(u) = self.recorder.upload.take() {
            // One the host never finished.
            self.end_upload(u).map_err(|e| failure(&e))?;
        }
        let name = short_name(name).ok_or(Failure::Refused)?;
        if self.exists(&name)? {
            return Err(Failure::Refused);
        }
        let volume = &self.recorder.volume;
        let reserve = RESERVE.min(volume.size_bytes() / 8);
        if u64::from(size) + reserve > volume.free_bytes() {
            return Err(Failure::Full);
        }
        let r = &mut *self.recorder;
        r.kept = None;
        r.reading = None;
        let made = r.volume.create(self.disk, name).and_then(|mut file| {
            r.volume.commit::<D::Error>(&mut file, 0)?;
            r.volume.sync(self.disk)?;
            // The next call's entry, made now rather than during it.
            r.volume.make_room(self.disk)?;
            Ok(file)
        });
        let file = made.map_err(|e| failure(&e))?;
        r.upload = Some(Upload {
            file,
            size,
            written: 0,
            staged: 0,
        });
        Ok(file.index() + 1)
    }

    fn write(&mut self, handle: u32, mut bytes: &[u8]) -> Result<(), Failure> {
        let mut u = self.upload(handle)?;
        let taken = u64::from(u.written) + u.staged as u64;
        if taken + bytes.len() as u64 > u64::from(u.size) {
            // More than announced: the free space was checked for that.
            self.end_upload(u).ok();
            return Err(Failure::Refused);
        }
        let cluster = self.recorder.volume.cluster_blocks() as usize * BLOCK_SIZE;
        while !bytes.is_empty() {
            let k = (cluster - u.staged).min(bytes.len());
            let flat = self.recorder.ring.as_flattened_mut();
            flat[u.staged..u.staged + k].copy_from_slice(&bytes[..k]);
            u.staged += k;
            bytes = &bytes[k..];
            if u.staged == cluster
                && let Err(e) = self.flush_upload(&mut u)
            {
                // Keep what is on the card; the rest is lost.
                u.staged = 0;
                self.end_upload(u).ok();
                return Err(failure(&e));
            }
        }
        self.recorder.upload = Some(u);
        Ok(())
    }

    fn finish(&mut self, handle: u32) -> Result<(), Failure> {
        let u = self.upload(handle)?;
        self.end_upload(u).map_err(|e| failure(&e))?;
        self.recorder.copied = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
