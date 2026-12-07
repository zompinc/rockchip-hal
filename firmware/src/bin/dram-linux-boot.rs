//! Boots Linux: run with `rockchip-run --linux DIR`, which appends ramroot's
//! kernel, DTB and initramfs and Rockchip's BL31 after this program, with a
//! table saying where each goes (`tools/rockchip-run/src/linux.rs`).
//!
//! The program moves the payload out of the way, inflates the kernel,
//! copies the rest into place, cleans it all from the caches to DRAM, then
//! turns the MMU off and enters BL31 at EL3. BL31 enters the kernel at EL2
//! with the DTB's address in `x0`. Ends with `dram-linux-boot: entering BL31` or
//! `dram-linux-boot: failed: ...`.

#![no_std]
#![no_main]

use core::fmt::Write;
use miniz_oxide::inflate::{
    TINFLStatus,
    core::{DecompressorOxide, decompress, inflate_flags},
};
use rockchip_hal::{
    mmu, timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// The table's first eight bytes.
const MAGIC: &[u8; 8] = b"RKLINUX1";
/// rockchip-run puts the payload at this program's end rounded up to this.
const PAYLOAD_ALIGN: usize = 0x1_0000;
/// Where the payload moves before anything is unpacked.
const STAGING: usize = 0x1000_0000;
/// The end of DRAM; anything above is the SRAM, written a word at a time.
const DRAM_END: usize = 0x4000_0000;
const HEAD: usize = 64;
const ENTRY: usize = 40;
const COPY: u32 = 1;
const INFLATE: u32 = 2;

#[allow(unsafe_code)]
unsafe extern "C" {
    /// The end of this program's memory, from `link-dram.x`.
    static __bss_end: u8;
}

/// One entry of the table.
struct Entry {
    kind: u32,
    crc: u32,
    dest: usize,
    offset: usize,
    len: usize,
    dest_len: usize,
}

fn u32_at(t: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(t[at..at + 4].try_into().unwrap_or_default())
}

fn usize_at(t: &[u8], at: usize) -> usize {
    usize::try_from(u64::from_le_bytes(
        t[at..at + 8].try_into().unwrap_or_default(),
    ))
    .unwrap_or(usize::MAX)
}

#[allow(unsafe_code)]
fn main() -> ! {
    timer::init();
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} dram-linux-boot",
        env!("FIRMWARE_VERSION")
    )
    .ok();
    match unpack(&mut uart) {
        Ok((entry, args)) => {
            writeln!(
                uart,
                "dram-linux-boot: entering BL31 at {entry:#x}, x0 {:#x}",
                args[0]
            )
            .ok();
            uart.flush();
            // SAFETY: `unpack` cleaned everything it wrote to the point of
            // coherency, and BL31 starts with the MMU and caches off.
            unsafe { mmu::leave(entry, args) }
        }
        Err(e) => {
            writeln!(uart, "dram-linux-boot: failed: {e}").ok();
            halt()
        }
    }
}

/// Unpacks the payload; returns BL31's entry and arguments.
#[allow(unsafe_code)]
fn unpack(uart: &mut Uart2) -> Result<(usize, [u64; 4]), &'static str> {
    let payload = core::ptr::addr_of!(__bss_end) as usize;
    let payload = payload.next_multiple_of(PAYLOAD_ALIGN);
    // SAFETY: rockchip-run loaded at least the table's header here, or the
    // DRAM holds whatever it held; either way it is readable memory.
    let head = unsafe { core::slice::from_raw_parts(payload as *const u8, HEAD) };
    if &head[..8] != MAGIC {
        return Err("no payload: run with rockchip-run --linux");
    }
    let total = usize_at(head, 8);
    if payload + total > STAGING {
        return Err("the payload overlaps the staging area");
    }
    let start = timer::now_us();
    // SAFETY: both ranges are DRAM, apart (checked above), and nothing else
    // refers to the staging area.
    unsafe { core::ptr::copy_nonoverlapping(payload as *const u8, STAGING as *mut u8, total) };
    // SAFETY: just written; only read from here on.
    let t = unsafe { core::slice::from_raw_parts(STAGING as *const u8, total) };
    let entry = usize_at(t, 16);
    let args = [0, 1, 2, 3]
        .map(|i| u64::from_le_bytes(t[24 + 8 * i..32 + 8 * i].try_into().unwrap_or_default()));
    let count = usize_at(t, 56);
    writeln!(
        uart,
        "dram-linux-boot: {total} bytes, {count} parts, moved in {} ms",
        (timer::now_us() - start) / 1000
    )
    .ok();

    for i in 0..count {
        let at = HEAD + ENTRY * i;
        if at + ENTRY > total {
            return Err("table truncated");
        }
        let e = Entry {
            kind: u32_at(t, at),
            crc: u32_at(t, at + 4),
            dest: usize_at(t, at + 8),
            offset: usize_at(t, at + 16),
            len: usize_at(t, at + 24),
            dest_len: usize_at(t, at + 32),
        };
        let data = t
            .get(e.offset..e.offset + e.len)
            .ok_or("entry data out of range")?;
        if e.dest < payload && e.dest + e.dest_len > 0 && e.dest < DRAM_END {
            return Err("an entry would overwrite this program");
        }
        if e.dest < STAGING + total && e.dest + e.dest_len > STAGING {
            return Err("an entry would overwrite the staging area");
        }
        let start = timer::now_us();
        match e.kind {
            COPY if e.dest < DRAM_END => {
                // SAFETY: DRAM outside this program and the staging area
                // (checked above), which nothing else refers to.
                unsafe {
                    let dest = e.dest as *mut u8;
                    core::ptr::copy_nonoverlapping(data.as_ptr(), dest, e.len);
                    core::ptr::write_bytes(dest.add(e.len), 0, e.dest_len.saturating_sub(e.len));
                }
            }
            COPY => copy_words(e.dest, data, e.dest_len),
            INFLATE => {
                // SAFETY: as for a copy.
                let out = unsafe { core::slice::from_raw_parts_mut(e.dest as *mut u8, e.dest_len) };
                inflate(data, out)?;
                if crc32(out) != e.crc {
                    return Err("the kernel's CRC-32 does not match");
                }
            }
            _ => return Err("unknown entry kind"),
        }
        writeln!(
            uart,
            "dram-linux-boot: {:#010x}: {} bytes ({} ms)",
            e.dest,
            e.dest_len,
            (timer::now_us() - start) / 1000
        )
        .ok();
        mmu::clean_to_poc(e.dest, e.dest_len);
    }
    Ok((entry, args))
}

/// Copies `data` to the SRAM a 32-bit word at a time, zero-filled to
/// `len`: parts of it are mapped as Device memory, where unaligned or
/// paired accesses fault.
#[allow(unsafe_code)]
fn copy_words(dest: usize, data: &[u8], len: usize) {
    for (i, at) in (0..len).step_by(4).enumerate() {
        let mut word = [0u8; 4];
        for (j, b) in word.iter_mut().enumerate() {
            *b = data.get(at + j).copied().unwrap_or(0);
        }
        // SAFETY: the SRAM, word-aligned (BL31's segments are), which this
        // program does not use.
        unsafe { core::ptr::write_volatile((dest + 4 * i) as *mut u32, u32::from_le_bytes(word)) };
    }
}

/// Inflates a raw deflate stream that fills `out` exactly.
fn inflate(data: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
    let mut state = DecompressorOxide::new();
    let (status, _, written) = decompress(
        &mut state,
        data,
        out,
        0,
        inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
    );
    match status {
        TINFLStatus::Done if written == out.len() => Ok(()),
        TINFLStatus::Done => Err("the kernel inflated to the wrong size"),
        _ => Err("the kernel does not inflate"),
    }
}

/// CRC-32 (IEEE, as gzip uses), a byte at a time from a table.
fn crc32(data: &[u8]) -> u32 {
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
    !data.iter().fold(!0u32, |c, &b| {
        TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

fn halt() -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    halt()
}
