//! The resident loader: a program that stays at the top of DRAM, takes the
//! next program over USB, runs it, and gets the processor back when it ends,
//! so the boot ROM (whose USB device hangs after a reset, see
//! `docs/bench.md`) is needed only once per power-up.
//!
//! Getting the processor back is a reset of core 0 alone that starts it in
//! the loader instead of the boot ROM. Bits 12:11 of `PMU_SGRF_SOC_CON1`
//! choose what a core starts in after a reset: `00` the boot ROM, `01` the
//! PMU SRAM, `10` the system SRAM (from upstream TF-A's RK3568 port, which
//! restarts BL31 this way). [`install`] writes a trampoline to the start of
//! the PMU SRAM and sets `01`; [`exit`] resets core 0 through `RMR_EL3`. A
//! reset of the whole chip (`cru::reset`, a watchdog) clears the setting and
//! goes back to the boot ROM.
//!
//! The protocol ([`Header`], [`reply`]) runs over the loader's USB serial
//! port; `rockchip-run` is the other end. Each command is a 24-byte header,
//! then for [`WRITE`] its payload; each gets a 16-byte reply, which a long
//! [`STORE`] precedes with [`BUSY`] replies. `docs/loader-protocol.md` has
//! the bytes.

use crate::mmio;

/// Where the loader lives: the top 16 MiB of the 1 GiB of DRAM. Programs keep
/// below it.
pub const BASE: usize = 0x3F00_0000;
/// The end of DRAM, and of the loader's stack.
pub const END: usize = 0x4000_0000;

/// The PMU's secure GRF: `SOC_CON1` holds what a core starts in.
const PMU_SGRF_SOC_CON1: usize = 0xfdc0_0004;
/// Start in the PMU SRAM: bits 12:11 = `01`, with their write mask.
const REMAP_PMU_SRAM: u32 = 0x1800_0800;
/// The PMU SRAM.
const PMU_SRAM: usize = 0xfdcd_0000;
/// The trampoline: `ldr x1, target; br x1`, then the target.
const TRAMPOLINE: [u32; 2] = [0x5800_0041, 0xd61f_0020];

/// The magic that starts every header and reply: the protocol's, whatever
/// the chip.
pub const MAGIC: [u8; 4] = *b"RKL1";
/// The protocol's version, which [`HELLO`] answers with. Version 2 added
/// [`STORE`] and [`BOOT`]; version 3 [`BUSY`] and the board in [`HELLO`]'s
/// reply.
pub const VERSION: u32 = 3;
/// The board, in [`HELLO`]'s reply: the host knows from it where to stage a
/// slot image and how to lay one out. Four ASCII bytes; `RZ3W` is the Radxa
/// ZERO 3W.
pub const BOARD: [u8; 4] = *b"RZ3W";

/// Asks for the protocol's version and the board ([`hello`]).
pub const HELLO: u32 = 1;
/// Write the payload to `address`.
pub const WRITE: u32 = 2;
/// Run the program at `address`: the loader stops its USB device and jumps.
pub const RUN: u32 = 3;
/// Store the slot image of `length` bytes at `address` in DRAM (written
/// before with [`WRITE`]; no payload follows) to the SD card's spare slot,
/// and boot it on trial next. Replies with the slot's index.
pub const STORE: u32 = 4;
/// Boot the slot the SD card's boot log names, as at power-up with no PC:
/// the loader stops its USB device and starts the slot's program.
pub const BOOT: u32 = 5;

/// Reply statuses.
pub const OK: u32 = 0;
/// The header did not start with [`MAGIC`].
pub const BAD_MAGIC: u32 = 1;
/// An unknown command.
pub const BAD_COMMAND: u32 = 2;
/// A write or run outside the memory programs may use.
pub const OUT_OF_RANGE: u32 = 3;
/// The payload's CRC-32 did not match.
pub const BAD_CRC: u32 = 4;
/// [`STORE`] failed: no card, a card error, or not a valid slot image. The
/// loader's console says which.
pub const STORE_FAILED: u32 = 5;
/// Not an answer: the command is still running, and its reply follows. Sent
/// at least once a second during [`STORE`], with the image's bytes written
/// so far as the value.
pub const BUSY: u32 = 6;
/// How often a long command sends [`BUSY`], at least.
pub const BUSY_INTERVAL_US: u64 = 1_000_000;

/// The memory programs may be written to and run from: DRAM below the
/// loader, and the system SRAM above the boot ROM's first page.
pub const AREAS: [(usize, usize); 2] = [(0, BASE), (0xfdcc_1000, 0xfdcd_0000)];

/// Whether `len` bytes at `address` lie in one of [`AREAS`].
#[must_use]
pub fn allowed(address: u64, len: u64) -> bool {
    AREAS.iter().any(|&(start, end)| {
        address >= start as u64 && address.checked_add(len).is_some_and(|e| e <= end as u64)
    })
}

/// A command's header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    /// [`HELLO`], [`WRITE`] or [`RUN`].
    pub command: u32,
    /// Where to write, or what to run.
    pub address: u64,
    /// The payload's length.
    pub length: u32,
    /// The payload's CRC-32.
    pub crc: u32,
}

impl Header {
    /// Its length on the wire.
    pub const BYTES: usize = 24;

    /// Its bytes.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; Self::BYTES] {
        let mut b = [0; Self::BYTES];
        b[0..4].copy_from_slice(&MAGIC);
        b[4..8].copy_from_slice(&self.command.to_le_bytes());
        b[8..16].copy_from_slice(&self.address.to_le_bytes());
        b[16..20].copy_from_slice(&self.length.to_le_bytes());
        b[20..24].copy_from_slice(&self.crc.to_le_bytes());
        b
    }

    /// From its bytes.
    ///
    /// # Errors
    ///
    /// [`BAD_MAGIC`].
    pub fn parse(b: &[u8; Self::BYTES]) -> Result<Self, u32> {
        if b[0..4] != MAGIC {
            return Err(BAD_MAGIC);
        }
        let word = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        Ok(Self {
            command: word(4),
            address: u64::from(word(8)) | u64::from(word(12)) << 32,
            length: word(16),
            crc: word(20),
        })
    }
}

/// A reply: [`MAGIC`], a status and a value (the CRC-32 the loader computed
/// for [`WRITE`], the slot for [`STORE`]), then 4 zero bytes.
#[must_use]
pub fn reply(status: u32, value: u32) -> [u8; 16] {
    let mut b = [0; 16];
    b[0..4].copy_from_slice(&MAGIC);
    b[4..8].copy_from_slice(&status.to_le_bytes());
    b[8..12].copy_from_slice(&value.to_le_bytes());
    b
}

/// [`HELLO`]'s reply: [`VERSION`], then [`BOARD`] in the last 4 bytes.
#[must_use]
pub fn hello() -> [u8; 16] {
    let mut b = reply(OK, VERSION);
    b[12..16].copy_from_slice(&BOARD);
    b
}

/// CRC-32 (IEEE, as gzip uses), continued from `crc` (0 to start).
#[must_use]
pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    #[expect(clippy::cast_possible_truncation, reason = "i is below 256")]
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    !data.iter().fold(!crc, |c, &b| {
        TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

/// Makes a reset of core 0 start at `entry` (the loader's `_start`), which
/// must set its own stack: writes the trampoline to the PMU SRAM and sets
/// the remap.
pub fn install(entry: usize) {
    for (i, word) in TRAMPOLINE.iter().enumerate() {
        mmio::write(PMU_SRAM + i * 4, *word);
    }
    let entry = entry as u64;
    #[expect(clippy::cast_possible_truncation, reason = "halves of a u64")]
    {
        mmio::write(PMU_SRAM + 8, entry as u32);
        mmio::write(PMU_SRAM + 12, (entry >> 32) as u32);
    }
    mmio::write(PMU_SGRF_SOC_CON1, REMAP_PMU_SRAM);
}

/// Where the PMU SRAM keeps [`SLOT_BOOT`] across a core reset, past the
/// trampoline.
const SLOT_FLAG: usize = PMU_SRAM + 0x10;
/// The flag's value while a program booted from a slot runs.
const SLOT_BOOT: u32 = u32::from_le_bytes(*b"SLOT");

/// Records whether the program about to run was booted from a slot, so the
/// loader, when it comes back, knows whether a PC is driving it.
pub fn set_slot_boot(slot: bool) {
    mmio::write(SLOT_FLAG, if slot { SLOT_BOOT } else { 0 });
}

/// Whether the program that ran last was booted from a slot.
#[must_use]
pub fn slot_boot() -> bool {
    mmio::read(SLOT_FLAG) == SLOT_BOOT
}

/// Whether a loader is installed: the remap points at the PMU SRAM, and the
/// trampoline is there.
#[must_use]
pub fn installed() -> bool {
    mmio::read(PMU_SGRF_SOC_CON1) >> 11 & 3 == 1
        && mmio::read(PMU_SRAM) == TRAMPOLINE[0]
        && mmio::read(PMU_SRAM + 4) == TRAMPOLINE[1]
}

/// Goes back to the loader if one is installed, by resetting core 0; else
/// waits forever. For a program's end and its panic handler.
pub fn exit() -> ! {
    if installed() {
        reset_core();
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Resets core 0 through `RMR_EL3`: a warm reset, back into `AArch64`.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
fn reset_core() -> ! {
    // SAFETY: asks for the core's reset; nothing runs after it.
    unsafe {
        core::arch::asm!(
            "dsb sy",
            "msr rmr_el3, {rmr}",
            "isb",
            "2: wfi",
            "b 2b",
            rmr = in(reg) 0b11u64,
            options(noreturn, nostack),
        );
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn reset_core() -> ! {
    unreachable!("only the board resets its core")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trips() {
        let h = Header {
            command: WRITE,
            address: 0xfdcc_1000,
            length: 1234,
            crc: 0xDEAD_BEEF,
        };
        assert_eq!(Header::parse(&h.to_bytes()), Ok(h));
        let mut bad = h.to_bytes();
        bad[0] = b'X';
        assert_eq!(Header::parse(&bad), Err(BAD_MAGIC));
    }

    #[test]
    fn hello_names_the_version_and_board() {
        let b = hello();
        assert_eq!(&b[0..4], b"RKL1");
        assert_eq!(b[4..12], [0, 0, 0, 0, 3, 0, 0, 0]);
        assert_eq!(&b[12..16], b"RZ3W");
    }

    #[test]
    fn crc_is_gzip_s() {
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(crc32(0, b"1234"), b"56789"), 0xCBF4_3926);
    }

    #[test]
    fn areas() {
        assert!(allowed(0, 0x10_0000));
        assert!(!allowed(BASE as u64 - 4, 8));
        assert!(allowed(0xfdcc_1000, 0x1000));
        assert!(!allowed(0xfdcc_0000, 0x10));
        assert!(!allowed(u64::MAX, 2));
    }

    #[test]
    fn trampoline_loads_the_word_after_it() {
        // `ldr x1, #8`: imm19 = 2 words, Rt = 1.
        assert_eq!(TRAMPOLINE[0], 0x5800_0000 | (2 << 5) | 1);
    }
}
