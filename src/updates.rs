//! Signed updates from the card: a file named [`FILE`] among the
//! recordings, as a phone or PC copies it there over MTP. The program
//! checks its header against the product, the keys built into it and its
//! own version, writes the payload to the spare slot through ab-boot's
//! [`Installer`], which hashes the same bytes it writes, and sets that slot
//! to boot next on trial. The caller then returns to the loader, which
//! boots it.
//!
//! The recordings' file system and the slots share the card, in different
//! places (`slots`): both reach it one call at a time.

use crate::{
    fat32::Disk,
    mtp::{Failure, Object, Store as _},
    recorder::{Files, Recorder},
    sd::Block,
    slots::LAYOUT,
};
use ab_boot::{
    Slot,
    log::{BlockStore, BootLog},
    slot::{SlotWriter, WriteError},
    storage::{BLOCK, BlockDevice, Blocks},
    update::{self, HEADER_SIZE, InstallError, Installer, Update},
};
use core::cell::RefCell;

pub use ab_boot::update::PublicKey;

/// A block's size, as an offset.
#[expect(clippy::cast_possible_truncation, reason = "512")]
const BLOCK_BYTES: u32 = BLOCK as u32;
/// The header's size, as a file offset.
#[expect(clippy::cast_possible_truncation, reason = "256")]
const HEADER: u32 = HEADER_SIZE as u32;

/// The update's name on the card.
pub const FILE: &str = "UPDATE.BIN";
/// Boots the new slot gets to confirm itself.
pub const TRIES: u8 = 3;

/// What a program takes updates for.
#[derive(Clone, Copy, Debug)]
pub struct Product {
    /// Its name, as updates for it carry it.
    pub name: &'static [u8],
    /// The keys its updates may be signed with.
    pub keys: &'static [PublicKey],
    /// Its own version ([`update::version`]): updates must be newer.
    pub version: u64,
    /// The slot it runs from, if the loader booted it from one.
    pub slot: Option<Slot>,
}

/// What became of the card's update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// There is none, or only an empty placeholder: Android's file
    /// managers create one, then delete it and send the update in its
    /// place.
    None,
    /// It was refused, and deleted unless [`Refusal::NotNow`].
    Refused(Refusal),
    /// It is in `slot`, which boots next on trial.
    Installed {
        /// Its version.
        version: u64,
        /// The slot it is in.
        slot: Slot,
    },
}

/// Why an update was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Its header, signature or payload ([`update::Error`]).
    Update(update::Error),
    /// A major version more than one past this program's: a key that
    /// leaked could otherwise sign one that no later update could follow.
    TooFar,
    /// The file is not the header and the payload it describes.
    Size,
    /// The signed payload is not a bootable slot.
    NotASlot(ab_boot::slot::Error),
    /// A slot is on trial, or this program runs from the spare slot: once
    /// it confirms itself.
    NotNow,
}

/// What failed: the card, or a file on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem<E> {
    /// The card.
    Card(E),
    /// The recordings' file system.
    File(Failure),
}

/// How long the host must be quiet after a copy before the update is
/// looked for: after a copy, Android asks about the new file, and a board
/// gone to install it would fail the copy on the phone.
pub const QUIET_US: u64 = 2_000_000;

/// When to look for an update: once a copy has ended and the host has
/// then been quiet for [`QUIET_US`]. Times are in microseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct AfterCopy {
    due: Option<u64>,
}

impl AfterCopy {
    /// A copy ended at `now`.
    pub fn copied(&mut self, now: u64) {
        self.due = Some(now + QUIET_US);
    }

    /// The host was busy at `now`: a copy's wait starts again.
    pub fn busy(&mut self, now: u64) {
        if let Some(due) = &mut self.due {
            *due = now + QUIET_US;
        }
    }

    /// Whether to look now; once per wait.
    pub fn due(&mut self, now: u64) -> bool {
        let due = self.due.is_some_and(|d| now >= d);
        if due {
            self.due = None;
        }
        due
    }
}

/// Installs the card's update, if there is one and it checks out, and
/// deletes it, unless it must wait ([`Refusal::NotNow`]). Reads it `buf` at
/// a time, calling `tick` after each piece and each directory block (for a
/// watchdog). A spare slot it began to write and did not set to boot loses
/// its header, so that nothing falls back to it.
///
/// # Errors
///
/// [`Problem`] if the card fails. No slot is then set to boot.
///
/// # Panics
///
/// If `buf` is empty.
pub fn install<C: Disk + BlockDevice<Error = <C as Disk>::Error>>(
    card: &mut C,
    recorder: &mut Recorder,
    product: &Product,
    buf: &mut [u8],
    mut tick: impl FnMut(),
) -> Result<Outcome, Problem<<C as Disk>::Error>> {
    assert!(!buf.is_empty(), "a buffer to read the update into");
    let cell = RefCell::new(card);
    let mut disk = Shared(&cell);
    let mut files = recorder.files(&mut disk);
    let Some(found) = files.find(FILE, &mut tick).map_err(Problem::File)? else {
        return Ok(Outcome::None);
    };
    if found.size == 0 {
        return Ok(Outcome::None);
    }
    let mut written = None;
    let result = attempt(
        &cell,
        &mut files,
        &found,
        product,
        buf,
        &mut tick,
        &mut written,
    );
    let installed = matches!(result, Ok(Outcome::Installed { .. }));
    if let (Some(spare), false) = (written, installed) {
        // Best effort: the card may be what failed.
        let start = LAYOUT.offset(spare) / BLOCK_BYTES;
        BlockDevice::write(&mut Shared(&cell), start, &[[0; BLOCK]]).ok();
    }
    if !matches!(result, Ok(Outcome::Refused(Refusal::NotNow)) | Err(_)) {
        // Installed, or refused: of no more use either way, and one kept
        // would be checked, and perhaps written, again after every copy.
        // Best effort: a slot set to boot stays set.
        files.delete(found.handle).ok();
    }
    result
}

/// Checks the update `found` and writes it to the spare slot, setting
/// `written` once it begins to; sets the slot to boot only if it checks
/// out.
fn attempt<C: Disk + BlockDevice<Error = <C as Disk>::Error>>(
    cell: &RefCell<&mut C>,
    files: &mut Files<'_, Shared<'_, '_, C>>,
    found: &Object,
    product: &Product,
    buf: &mut [u8],
    tick: &mut impl FnMut(),
    written: &mut Option<Slot>,
) -> Result<Outcome, Problem<<C as Disk>::Error>> {
    let mut header = [0; HEADER_SIZE];
    if found.size < HEADER
        || files
            .read(found.handle, 0, &mut header)
            .map_err(Problem::File)?
            != HEADER_SIZE
    {
        return Ok(Outcome::Refused(Refusal::Update(
            update::Error::NotAnUpdate,
        )));
    }
    let update = match Update::parse(
        &header,
        product.name,
        product.keys,
        product.version,
        LAYOUT.slot_size,
    ) {
        Ok(u) => u,
        Err(e) => return Ok(Outcome::Refused(Refusal::Update(e))),
    };
    if update.version >> 48 > (product.version >> 48) + 1 {
        return Ok(Outcome::Refused(Refusal::TooFar));
    }
    if u64::from(found.size) != HEADER_SIZE as u64 + u64::from(update.length) {
        return Ok(Outcome::Refused(Refusal::Size));
    }
    let mut log =
        BootLog::open(BlockStore::new(Shared(cell), LAYOUT.log)).map_err(Problem::Card)?;
    let state = log.state();
    let spare = state.confirmed.other();
    if state.trial.is_some() || product.slot == Some(spare) {
        return Ok(Outcome::Refused(Refusal::NotNow));
    }
    *written = Some(spare);
    let mut writing = Installer::new(
        &update,
        SlotWriter::new(Blocks::new(Shared(cell)), &LAYOUT, spare),
    );
    let mut at = HEADER;
    while at < found.size {
        let want = buf.len().min((found.size - at) as usize);
        let n = files
            .read(found.handle, at, &mut buf[..want])
            .map_err(Problem::File)?;
        if n == 0 {
            return Err(Problem::File(Failure::Gone));
        }
        writing.write(&buf[..n]).map_err(|e| match e {
            WriteError::Flash(e) => Problem::Card(e),
            // The header's length fits a slot: never.
            WriteError::TooLong | WriteError::Slot(_) => Problem::File(Failure::Refused),
        })?;
        #[expect(clippy::cast_possible_truncation, reason = "at most the buffer")]
        {
            at += n as u32;
        }
        tick();
    }
    let checked = match writing.finish() {
        Ok((blocks, checked)) => {
            blocks.into_inner().map_err(Problem::Card)?;
            checked
        }
        Err(InstallError::Update(e)) => return Ok(Outcome::Refused(Refusal::Update(e))),
        Err(InstallError::Slot(WriteError::Slot(e))) => {
            return Ok(Outcome::Refused(Refusal::NotASlot(e)));
        }
        Err(InstallError::Slot(WriteError::Flash(e))) => return Err(Problem::Card(e)),
        Err(InstallError::Slot(WriteError::TooLong)) => {
            return Err(Problem::File(Failure::Refused));
        }
    };
    log.try_update(&checked, TRIES).map_err(Problem::Card)?;
    Ok(Outcome::Installed {
        version: update.version,
        slot: checked.slot(),
    })
}

/// The card, shared by the file system and the slots: each borrows it for
/// one call.
struct Shared<'a, 'c, C>(&'a RefCell<&'c mut C>);

impl<C> Clone for Shared<'_, '_, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C> Copy for Shared<'_, '_, C> {}

impl<C: Disk> Disk for Shared<'_, '_, C> {
    type Error = C::Error;

    fn blocks(&self) -> u64 {
        self.0.borrow().blocks()
    }

    fn read(&mut self, start: u64, buf: &mut [Block]) -> Result<(), C::Error> {
        self.0.borrow_mut().read(start, buf)
    }

    fn write(&mut self, start: u64, buf: &[Block]) -> Result<(), C::Error> {
        self.0.borrow_mut().write(start, buf)
    }
}

impl<C: BlockDevice> BlockDevice for Shared<'_, '_, C> {
    type Error = C::Error;

    fn read(&mut self, first: u32, blocks: &mut [[u8; BLOCK]]) -> Result<(), C::Error> {
        self.0.borrow_mut().read(first, blocks)
    }

    fn write(&mut self, first: u32, blocks: &[[u8; BLOCK]]) -> Result<(), C::Error> {
        self.0.borrow_mut().write(first, blocks)
    }
}

#[cfg(test)]
mod tests;
