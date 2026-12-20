#![expect(clippy::cast_possible_truncation, reason = "test files, all small")]

extern crate std;

use super::*;
use crate::fat32::{
    Volume, partition,
    testing::{Memory, formatted},
};
use crate::mtp::Store;
use ab_boot::{log::State, slot, update::sign};
use std::{boxed::Box, vec::Vec};

const SEED: [u8; 32] = [3; 32];
const OTHER: [u8; 32] = [4; 32];
const NAME: &[u8] = b"call-recorder";
const RUNNING: u64 = update::version(0, 1, 80);

/// The card as both the file system and the slots see it.
struct Card(Memory);

impl Disk for Card {
    type Error = ();

    fn blocks(&self) -> u64 {
        self.0.blocks()
    }

    fn read(&mut self, start: u64, buf: &mut [Block]) -> Result<(), ()> {
        self.0.read(start, buf)
    }

    fn write(&mut self, start: u64, buf: &[Block]) -> Result<(), ()> {
        self.0.write(start, buf)
    }
}

impl BlockDevice for Card {
    type Error = ();

    fn read(&mut self, first: u32, blocks: &mut [[u8; BLOCK]]) -> Result<(), ()> {
        self.0.read(u64::from(first), blocks)
    }

    fn write(&mut self, first: u32, blocks: &[[u8; BLOCK]]) -> Result<(), ()> {
        self.0.write(u64::from(first), blocks)
    }
}

fn keys() -> &'static [PublicKey] {
    Box::leak(Box::new([update::public_key(&SEED)]))
}

fn product() -> Product {
    Product {
        name: NAME,
        keys: keys(),
        version: RUNNING,
        slot: Some(Slot::A),
    }
}

fn setup() -> (Card, Recorder) {
    let mut card = Card(formatted());
    let (start, _) = partition(&mut card).unwrap().unwrap();
    let mut volume = Volume::open(&mut card, start, b"CALL").unwrap();
    let ring = Box::leak(std::vec![[0u8; 512]; 64].into_boxed_slice());
    volume.seek_free(&mut card, ring, || {}).unwrap();
    (card, Recorder::new(volume, ring))
}

fn image(program: &[u8]) -> Vec<u8> {
    slot::build(&LAYOUT, 0, program, &[(0x10_0000, b"data")]).unwrap()
}

/// Copies `bytes` onto the card as `name`, as MTP would.
fn copy(card: &mut Card, rec: &mut Recorder, name: &str, bytes: &[u8]) {
    let mut files = rec.files(card);
    let handle = files.create(name, bytes.len() as u32).unwrap();
    for chunk in bytes.chunks(1000) {
        files.write(handle, chunk).unwrap();
    }
    files.finish(handle).unwrap();
}

fn run(card: &mut Card, rec: &mut Recorder, product: &Product) -> Outcome {
    let mut buf = [0; 4096];
    let mut ticks = 0;
    let outcome = install(card, rec, product, &mut buf, || ticks += 1).unwrap();
    if matches!(outcome, Outcome::Installed { .. }) {
        assert!(ticks >= 1);
    }
    outcome
}

fn names(card: &mut Card, rec: &mut Recorder) -> Vec<std::string::String> {
    let mut files = rec.files(card);
    let mut out = Vec::new();
    let mut after = 0;
    while let Some(o) = files.next(after).unwrap() {
        out.push(o.name().into());
        after = o.handle;
    }
    out
}

fn log_state(card: &mut Card) -> State {
    BootLog::open(BlockStore::new(card, LAYOUT.log))
        .unwrap()
        .state()
}

#[test]
fn an_update_is_installed_tried_and_removed() {
    let (mut card, mut rec) = setup();
    let image = image(&[0x5A; 10_000]);
    let update = sign(NAME, update::version(0, 1, 81), &image, &SEED);
    copy(&mut card, &mut rec, "update.bin", &update);
    assert!(rec.take_copied());
    assert!(!rec.take_copied());
    assert_eq!(
        run(&mut card, &mut rec, &product()),
        Outcome::Installed {
            version: update::version(0, 1, 81),
            slot: Slot::B
        }
    );
    let state = log_state(&mut card);
    assert_eq!(
        (state.confirmed, state.trial.unwrap().slot),
        (Slot::A, Slot::B)
    );
    let header = slot::verify(&mut Blocks::new(&mut card), &LAYOUT, Slot::B).unwrap();
    assert_eq!(header.length as usize, image.len());
    assert_eq!(names(&mut card, &mut rec), [""; 0]);
    assert_eq!(run(&mut card, &mut rec, &product()), Outcome::None);
}

#[test]
fn a_changed_payload_is_not_tried_and_goes() {
    let (mut card, mut rec) = setup();
    let mut update = sign(NAME, update::version(0, 1, 81), &image(b"program"), &SEED);
    let last = update.len() - 1;
    update[last] ^= 1;
    copy(&mut card, &mut rec, "UPDATE.BIN", &update);
    assert_eq!(
        run(&mut card, &mut rec, &product()),
        Outcome::Refused(Refusal::Update(update::Error::Digest))
    );
    assert_eq!(log_state(&mut card).trial, None);
    assert_eq!(names(&mut card, &mut rec), [""; 0]);
}

#[test]
fn refusals_leave_the_log_alone() {
    let cases: [(Vec<u8>, Refusal); 4] = [
        (
            sign(NAME, update::version(0, 1, 81), &image(b"p"), &OTHER),
            Refusal::Update(update::Error::UnknownKey),
        ),
        (
            sign(b"other", update::version(0, 1, 81), &image(b"p"), &SEED),
            Refusal::Update(update::Error::Product),
        ),
        (
            sign(NAME, update::version(2, 0, 0), &image(b"p"), &SEED),
            Refusal::TooFar,
        ),
        (
            sign(NAME, update::version(0, 1, 81), b"not a slot at all", &SEED),
            Refusal::NotASlot(slot::Error::Empty),
        ),
    ];
    for (update, refusal) in cases {
        let (mut card, mut rec) = setup();
        copy(&mut card, &mut rec, "UPDATE.BIN", &update);
        assert_eq!(
            run(&mut card, &mut rec, &product()),
            Outcome::Refused(refusal)
        );
        assert_eq!(log_state(&mut card).trial, None, "{refusal:?}");
        // Refused for good: checked once, not after every copy.
        assert_eq!(names(&mut card, &mut rec), [""; 0], "{refusal:?}");
    }
}

#[test]
fn more_bytes_than_the_header_says_are_refused() {
    let (mut card, mut rec) = setup();
    let mut update = sign(NAME, update::version(0, 1, 81), &image(b"p"), &SEED);
    update.push(0);
    copy(&mut card, &mut rec, "UPDATE.BIN", &update);
    assert_eq!(
        run(&mut card, &mut rec, &product()),
        Outcome::Refused(Refusal::Size)
    );
}

#[test]
fn one_not_newer_is_deleted() {
    for version in [RUNNING, update::version(0, 1, 79)] {
        let (mut card, mut rec) = setup();
        let update = sign(NAME, version, &image(b"p"), &SEED);
        copy(&mut card, &mut rec, "UPDATE.BIN", &update);
        assert_eq!(
            run(&mut card, &mut rec, &product()),
            Outcome::Refused(Refusal::Update(update::Error::NotNewer))
        );
        assert_eq!(names(&mut card, &mut rec), [""; 0]);
    }
}

#[test]
fn nothing_is_written_during_a_trial_or_over_the_running_slot() {
    let update = sign(NAME, update::version(0, 1, 81), &image(b"p"), &SEED);
    let (mut card, mut rec) = setup();
    copy(&mut card, &mut rec, "UPDATE.BIN", &update);
    BootLog::open(BlockStore::new(&mut card, LAYOUT.log))
        .unwrap()
        .try_slot(Slot::B, 3)
        .unwrap();
    assert_eq!(
        run(&mut card, &mut rec, &product()),
        Outcome::Refused(Refusal::NotNow)
    );
    // For later, once the trial ends.
    assert_eq!(names(&mut card, &mut rec), ["UPDATE.BIN"]);
    let (mut card, mut rec) = setup();
    copy(&mut card, &mut rec, "UPDATE.BIN", &update);
    let running_spare = Product {
        slot: Some(Slot::B),
        ..product()
    };
    assert_eq!(
        run(&mut card, &mut rec, &running_spare),
        Outcome::Refused(Refusal::NotNow)
    );
    assert!(slot::verify(&mut Blocks::new(&mut card), &LAYOUT, Slot::B).is_err());
}

#[test]
fn other_files_are_left_alone() {
    let (mut card, mut rec) = setup();
    copy(&mut card, &mut rec, "NOTES.TXT", &[1; 5000]);
    let update = sign(NAME, update::version(0, 1, 81), &image(&[7; 3000]), &SEED);
    copy(&mut card, &mut rec, "UPDATE.BIN", &update);
    assert!(matches!(
        run(&mut card, &mut rec, &product()),
        Outcome::Installed { .. }
    ));
    assert_eq!(names(&mut card, &mut rec), ["NOTES.TXT"]);
    let mut back = [0; 5000];
    let mut files = rec.files(&mut card);
    let handle = files.next(0).unwrap().unwrap().handle;
    assert_eq!(files.read(handle, 0, &mut back), Ok(5000));
    assert_eq!(back, [1; 5000]);
}

#[test]
fn a_refused_payload_leaves_no_slot_to_fall_back_to() {
    // A real header, then a slot of the sender's own, valid in itself: it
    // fails the signed digest, and must not stay bootable in the spare.
    // Whole blocks, so that the last is written before the check.
    let mut release = image(&[1; 4000]);
    release.resize(release.len().next_multiple_of(512), 0);
    let signed = sign(NAME, update::version(0, 1, 81), &release, &SEED);
    let mut own = image(&[2; 4000]);
    own.resize(release.len(), 0);
    let mut update = signed[..HEADER_SIZE].to_vec();
    update.extend_from_slice(&own);
    let (mut card, mut rec) = setup();
    copy(&mut card, &mut rec, "UPDATE.BIN", &update);
    assert_eq!(
        run(&mut card, &mut rec, &product()),
        Outcome::Refused(Refusal::Update(update::Error::Digest))
    );
    assert_eq!(log_state(&mut card).trial, None);
    assert!(slot::verify(&mut Blocks::new(&mut card), &LAYOUT, Slot::B).is_err());
}

#[test]
fn the_update_is_found_after_many_files_reading_each_block_once() {
    let (mut card, mut rec) = setup();
    for n in 0..300 {
        copy(&mut card, &mut rec, &std::format!("F{n}.TXT"), &[]);
    }
    let update = sign(NAME, update::version(0, 1, 81), &image(b"p"), &SEED);
    copy(&mut card, &mut rec, "UPDATE.BIN", &update);
    let mut blocks = 0;
    let found = rec
        .files(&mut card)
        .find("update.bin", || blocks += 1)
        .unwrap()
        .unwrap();
    assert_eq!(found.name(), "UPDATE.BIN");
    // 302 entries, the label's included, 16 a block.
    assert_eq!(blocks, 302_usize.div_ceil(16));
    assert!(matches!(
        run(&mut card, &mut rec, &product()),
        Outcome::Installed { .. }
    ));
}

#[test]
fn an_empty_placeholder_is_kept_for_the_copy_that_replaces_it() {
    // Android's file managers create an empty file first, then delete it
    // and send the update in its place.
    let (mut card, mut rec) = setup();
    copy(&mut card, &mut rec, "UPDATE.BIN", &[]);
    assert!(rec.take_copied());
    assert_eq!(run(&mut card, &mut rec, &product()), Outcome::None);
    assert_eq!(names(&mut card, &mut rec), ["UPDATE.BIN"]);
    {
        let mut files = rec.files(&mut card);
        let placeholder = files.find(FILE, || {}).unwrap().unwrap();
        files.delete(placeholder.handle).unwrap();
    }
    let update = sign(NAME, update::version(0, 1, 81), &image(b"p"), &SEED);
    copy(&mut card, &mut rec, "UPDATE.BIN", &update);
    assert_eq!(
        run(&mut card, &mut rec, &product()),
        Outcome::Installed {
            version: update::version(0, 1, 81),
            slot: Slot::B
        }
    );
}

#[test]
fn an_update_waits_for_the_host_to_be_quiet_after_a_copy() {
    let mut after = AfterCopy::default();
    assert!(!after.due(0));
    after.copied(1_000);
    assert!(!after.due(1_000));
    // Android asks about the new file.
    after.busy(1_500);
    assert!(!after.due(1_000 + QUIET_US));
    assert!(after.due(1_500 + QUIET_US));
    assert!(!after.due(1_500 + 2 * QUIET_US));
    // Busy with no copy: nothing to wait for.
    after.busy(10 * QUIET_US);
    assert!(!after.due(20 * QUIET_US));
}
