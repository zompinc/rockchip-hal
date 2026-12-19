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
    mtp::{Failure, Store as _},
    recorder::Recorder,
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
    /// There is none.
    None,
    /// It was refused, and left on the card; one not newer is deleted.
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

/// Installs the card's update, if there is one and it checks out. Reads it
/// `buf` at a time, calling `tick` after each (for a watchdog).
///
/// # Errors
///
/// [`Problem`] if the card fails, which may leave the spare slot unbootable
/// but never set to boot.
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
    let Some(found) = find(&mut files)? else {
        return Ok(Outcome::None);
    };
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
        Err(e) => {
            if e == update::Error::NotNewer {
                // Installed already, or older: of no more use.
                files.delete(found.handle).map_err(Problem::File)?;
            }
            return Ok(Outcome::Refused(Refusal::Update(e)));
        }
    };
    if update.version >> 48 > (product.version >> 48) + 1 {
        return Ok(Outcome::Refused(Refusal::TooFar));
    }
    if u64::from(found.size) != HEADER_SIZE as u64 + u64::from(update.length) {
        return Ok(Outcome::Refused(Refusal::Size));
    }
    let mut log =
        BootLog::open(BlockStore::new(Shared(&cell), LAYOUT.log)).map_err(Problem::Card)?;
    let state = log.state();
    let spare = state.confirmed.other();
    if state.trial.is_some() || product.slot == Some(spare) {
        return Ok(Outcome::Refused(Refusal::NotNow));
    }
    let mut writing = Installer::new(
        &update,
        SlotWriter::new(Blocks::new(Shared(&cell)), &LAYOUT, spare),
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
    files.delete(found.handle).map_err(Problem::File)?;
    Ok(Outcome::Installed {
        version: update.version,
        slot: checked.slot(),
    })
}

/// The update among the files, if any.
fn find<E>(files: &mut impl crate::mtp::Store) -> Result<Option<crate::mtp::Object>, Problem<E>> {
    let mut after = 0;
    while let Some(object) = files.next(after).map_err(Problem::File)? {
        if object.name().eq_ignore_ascii_case(FILE) {
            return Ok(Some(object));
        }
        after = object.handle;
    }
    Ok(None)
}

/// The card, shared by the file system and the slots: each borrows it for
/// one call.
struct Shared<'a, C>(&'a RefCell<&'a mut C>);

impl<C> Clone for Shared<'_, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C> Copy for Shared<'_, C> {}

impl<C: Disk> Disk for Shared<'_, C> {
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

impl<C: BlockDevice> BlockDevice for Shared<'_, C> {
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
