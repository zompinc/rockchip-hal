//! Packs a Linux boot for `dram-linux-boot`, the stub in `firmware/`: the files
//! ramroot makes (`Image.gz`, `board.dtb`, `initramfs.cpio.gz`,
//! `cmdline.txt`) and Rockchip's BL31 (TF-A), laid out in DRAM by a table
//! the stub follows.
//!
//! The boot ROM loads the stub and the payload after it at the start of
//! DRAM. The stub moves the payload out of the way, inflates the kernel,
//! copies the rest to the addresses below, then enters BL31 at EL3, which
//! enters the kernel at EL2 with the DTB's address in `x0`, as U-Boot's SPL
//! does. The DTB is changed here, on the host: `/memory`, `/chosen` (the
//! command line and the initramfs) and the console rate.
//!
//! | Address        | What                                      |
//! | -------------- | ----------------------------------------- |
//! | `0x0000_0000`  | the stub, below BL31                      |
//! | BL31's ELF     | BL31 (from `0x4_0000`), and SRAM parts    |
//! | `0x0020_0000`  | the kernel, inflated                      |
//! | `0x0800_0000`  | the DTB                                   |
//! | `0x0810_0000`  | BL31's parameters                         |
//! | `0x0820_0000`  | the initramfs                             |
//! | `0x1000_0000`  | where the stub moves the payload first    |

use crate::fdt::{self, Fdt};
use object::{Object, ObjectSegment};
use std::io::Read;
use std::path::Path;

type Result<T> = std::result::Result<T, String>;

/// The table's first eight bytes.
const MAGIC: &[u8; 8] = b"RKLINUX1";
/// The payload starts at the stub's end rounded up to this.
pub const PAYLOAD_ALIGN: u64 = 0x1_0000;

const KERNEL: u64 = 0x0020_0000;
const DTB: u64 = 0x0800_0000;
const PARAMS: u64 = 0x0810_0000;
const INITRD: u64 = 0x0820_0000;
const STAGING: u64 = 0x1000_0000;
/// The stub's stack starts here (`link-dram.x`); the kernel must end below.
const STUB_STACK: u64 = 0x03F0_0000;
/// The ZERO 3W's DRAM.
const DRAM_SIZE: u64 = 0x4000_0000;

/// An entry's kinds, as the stub reads them.
const COPY: u32 = 1;
const INFLATE: u32 = 2;

/// TF-A's parameter types (`include/export/common/param_header_exp.h`), the
/// image id it enters next (`BL33_IMAGE_ID`), and `SPSR_EL3` for `EL2h` with
/// interrupts masked.
const PARAM_EP: u8 = 1;
const PARAM_IMAGE_BINARY: u8 = 2;
const PARAM_BL_PARAMS: u8 = 5;
const VERSION_2: u8 = 2;
const EP_NON_SECURE: u32 = 1;
const BL33_IMAGE_ID: u32 = 5;
const SPSR_EL2H_MASKED: u32 = 0x3C9;

/// What the stub copies or inflates, from the payload to `dest`.
struct Entry {
    kind: u32,
    dest: u64,
    data: Vec<u8>,
    /// The bytes at `dest` afterwards: zero-filled past a copy's data, or an
    /// inflate's output.
    dest_len: u64,
    /// An inflate's CRC-32 of its output, else 0.
    crc: u32,
    what: String,
}

/// The rate to give the console, in the command line and the DTB.
pub struct Options<'a> {
    pub dir: &'a Path,
    pub bl31: &'a Path,
    pub baud: u32,
}

/// The payload to append to the stub, and a description of each part.
pub fn pack(opts: &Options) -> Result<(Vec<u8>, Vec<String>)> {
    let read = |name: &str| {
        let p = opts.dir.join(name);
        std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))
    };
    let mut entries = bl31(opts.bl31)?;
    let bl31_end = entries
        .iter()
        .filter(|e| e.dest < DRAM_SIZE)
        .map(|e| e.dest + e.dest_len)
        .max()
        .unwrap_or(0);
    let bl31_entry = bl31_entry(opts.bl31)?;
    if bl31_end > KERNEL {
        return Err(format!(
            "BL31 reaches {bl31_end:#x}, past the kernel at {KERNEL:#x}"
        ));
    }

    let gz = read("Image.gz")?;
    let kernel = Gzip::parse(&gz)?;
    let image_size = kernel_size(&gz)?;
    if KERNEL + image_size > STUB_STACK {
        return Err(format!(
            "the kernel needs {image_size:#x} bytes from {KERNEL:#x}, past {STUB_STACK:#x}"
        ));
    }
    entries.push(Entry {
        kind: INFLATE,
        dest: KERNEL,
        data: gz[kernel.deflate.clone()].to_vec(),
        dest_len: u64::from(kernel.size),
        crc: kernel.crc,
        what: format!("kernel, {} bytes inflated", kernel.size),
    });

    let initrd = read("initramfs.cpio.gz")?;
    let initrd_end = INITRD + initrd.len() as u64;
    if initrd_end > STAGING {
        return Err("the initramfs runs into the staging area".into());
    }
    let cmdline =
        String::from_utf8(read("cmdline.txt")?).map_err(|_| "cmdline.txt is not UTF-8")?;
    let cmdline = with_baud(cmdline.trim(), opts.baud);
    // Reserve BL31's DRAM, rounded up to 1 MiB, as U-Boot does for it.
    let reserve = bl31_end.next_multiple_of(0x10_0000);
    let dtb = patch_dtb(
        &read("board.dtb")?,
        &cmdline,
        (INITRD, initrd_end),
        reserve,
        opts.baud,
    )?;
    if DTB + dtb.len() as u64 > PARAMS {
        return Err("the DTB runs into BL31's parameters".into());
    }
    entries.push(copy(DTB, dtb, "DTB".into()));
    entries.push(copy(
        PARAMS,
        bl_params(KERNEL, image_size, DTB),
        "BL31 parameters".into(),
    ));
    entries.push(copy(INITRD, initrd, "initramfs".into()));

    let what = entries
        .iter()
        .map(|e| format!("{:#010x}: {}", e.dest, e.what))
        .chain([format!("command line: {cmdline}")])
        .collect();
    // BL31 takes its parameters in x0 and the platform's (a DTB) in x1.
    Ok((table(bl31_entry, [PARAMS, DTB, 0, 0], &entries), what))
}

fn copy(dest: u64, data: Vec<u8>, what: String) -> Entry {
    Entry {
        kind: COPY,
        dest,
        dest_len: data.len() as u64,
        data,
        crc: 0,
        what,
    }
}

/// BL31's loadable segments, each zero-filled to its size in memory.
fn bl31(path: &Path) -> Result<Vec<Entry>> {
    let data = std::fs::read(path).map_err(|e| {
        format!(
            "BL31 {}: {e} (scripts/fetch-ddr-blob.sh downloads it)",
            path.display()
        )
    })?;
    let file = object::File::parse(&*data).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    for s in file.segments() {
        let bytes = s.data().map_err(|e| e.to_string())?;
        if s.size() == 0 {
            continue;
        }
        out.push(Entry {
            kind: COPY,
            dest: s.address(),
            data: bytes.to_vec(),
            dest_len: s.size(),
            crc: 0,
            what: format!("BL31, {} bytes ({} from the file)", s.size(), bytes.len()),
        });
    }
    if out.is_empty() {
        return Err(format!("{}: no loadable segments", path.display()));
    }
    Ok(out)
}

fn bl31_entry(path: &Path) -> Result<u64> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let file = object::File::parse(&*data).map_err(|e| e.to_string())?;
    Ok(file.entry())
}

/// A gzip member's deflate stream and trailer (RFC 1952).
struct Gzip {
    deflate: std::ops::Range<usize>,
    crc: u32,
    size: u32,
}

impl Gzip {
    fn parse(data: &[u8]) -> Result<Gzip> {
        const FHCRC: u8 = 2;
        const FEXTRA: u8 = 4;
        const FNAME: u8 = 8;
        const FCOMMENT: u8 = 16;
        if data.len() < 18 || data[..3] != [0x1F, 0x8B, 8] {
            return Err("Image.gz is not gzip".into());
        }
        let flags = data[3];
        let mut at = 10;
        if flags & FEXTRA != 0 {
            at += 2 + usize::from(u16::from_le_bytes([data[at], data[at + 1]]));
        }
        for flag in [FNAME, FCOMMENT] {
            if flags & flag != 0 {
                at += data[at..]
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or("gzip header not terminated")?
                    + 1;
            }
        }
        if flags & FHCRC != 0 {
            at += 2;
        }
        let end = data.len() - 8;
        let le = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
        Ok(Gzip {
            deflate: at..end,
            crc: le(end),
            size: le(end + 4),
        })
    }
}

/// The memory an arm64 kernel needs from where it is loaded: `image_size`
/// in its header (Documentation/arch/arm64/booting.rst).
fn kernel_size(gz: &[u8]) -> Result<u64> {
    let mut header = [0u8; 64];
    flate2::read::GzDecoder::new(gz)
        .read_exact(&mut header)
        .map_err(|e| format!("Image.gz: {e}"))?;
    if &header[56..60] != b"ARM\x64" {
        return Err("Image.gz does not hold an arm64 kernel".into());
    }
    let text_offset = u64::from_le_bytes(header[8..16].try_into().unwrap());
    if text_offset != 0 {
        return Err(format!(
            "the kernel's text offset is {text_offset:#x}, not 0"
        ));
    }
    Ok(u64::from_le_bytes(header[16..24].try_into().unwrap()))
}

/// The console UART, UART2, and its clock: Linux's 8250 early console
/// assumes 1.8432 MHz unless told.
const EARLYCON: &str = "earlycon=uart8250,mmio32,0xfe660000";
const UART_CLOCK: u32 = 24_000_000;
/// `/chosen/stdout-path`, which BL31 and the early console may read.
const STDOUT: &str = "serial2";

/// The command line with each serial console's rate set to `baud`, and an
/// early console on UART2 at that rate if there is none, so the kernel
/// prints from its first lines rather than once its console driver loads.
fn with_baud(cmdline: &str, baud: u32) -> String {
    let mut out: Vec<String> = cmdline
        .split_whitespace()
        .map(|arg| match arg.strip_prefix("console=") {
            Some(c) if c.starts_with("tty") => {
                let dev = c.split(',').next().unwrap_or(c);
                format!("console={dev},{baud}")
            }
            _ => arg.to_string(),
        })
        .collect();
    if !out.iter().any(|a| a.starts_with("earlycon")) {
        out.push(format!("{EARLYCON},{baud}n8,{UART_CLOCK}"));
    }
    out.join(" ")
}

/// What U-Boot would have added: `/memory`, `/chosen`, a reservation for
/// BL31, and the console rate for Rockchip's FIQ debugger.
fn patch_dtb(
    dtb: &[u8],
    cmdline: &str,
    (initrd, initrd_end): (u64, u64),
    reserve: u64,
    baud: u32,
) -> Result<Vec<u8>> {
    let mut fdt = Fdt::parse(dtb).map_err(|e| format!("board.dtb: {e}"))?;
    let two_cells = |v: u64| {
        let [h0, h1, h2, h3, l0, l1, l2, l3] = v.to_be_bytes();
        [[h0, h1, h2, h3], [l0, l1, l2, l3]].concat()
    };
    if fdt.root.prop("#address-cells") != Some(&fdt::cells(&[2])[..])
        || fdt.root.prop("#size-cells") != Some(&fdt::cells(&[2])[..])
    {
        return Err("board.dtb: expected two address and size cells".into());
    }
    let memory = fdt.node("/memory");
    memory.set("device_type", fdt::string("memory"));
    memory.set("reg", [two_cells(0), two_cells(DRAM_SIZE)].concat());
    fdt.reserved.push((0, reserve));

    let chosen = fdt.node("/chosen");
    chosen.set("bootargs", fdt::string(cmdline));
    chosen.set("stdout-path", fdt::string(&format!("{STDOUT}:{baud}n8")));
    chosen.set("linux,initrd-start", two_cells(initrd));
    chosen.set("linux,initrd-end", two_cells(initrd_end));

    let mut found = false;
    fdt.root.walk_mut(&mut |n| {
        if n.is_compatible("rockchip,fiq-debugger") {
            n.set("rockchip,baudrate", fdt::cells(&[baud]));
            found = true;
        }
    });
    if !found && cmdline.contains("ttyFIQ") {
        return Err("board.dtb has no rockchip,fiq-debugger for console=ttyFIQ0".into());
    }
    Ok(fdt.to_bytes())
}

/// TF-A's `bl_params_t`, version 2, listing BL33 only, laid out for
/// `PARAMS`: the list's header, one node, BL33's image and entry point.
fn bl_params(kernel: u64, size: u64, dtb: u64) -> Vec<u8> {
    const NODE: u64 = 0x10;
    const IMAGE: u64 = 0x40;
    const EP: u64 = 0x60;
    let header = |ty: u8, version: u8, size: u16, attr: u32| {
        let mut h = vec![ty, version];
        h.extend_from_slice(&size.to_le_bytes());
        h.extend_from_slice(&attr.to_le_bytes());
        h
    };
    let mut out = vec![0u8; 0x100];
    let mut put = |at: u64, bytes: &[u8]| {
        let at = usize::try_from(at).expect("an offset in the parameters");
        out[at..at + bytes.len()].copy_from_slice(bytes);
    };
    // bl_params_t: header, then the first node.
    put(0, &header(PARAM_BL_PARAMS, VERSION_2, 16, 0));
    put(8, &(PARAMS + NODE).to_le_bytes());
    // bl_params_node_t: image id, then pointers to the image and entry
    // point information and to the next node (none).
    put(NODE, &BL33_IMAGE_ID.to_le_bytes());
    put(NODE + 8, &(PARAMS + IMAGE).to_le_bytes());
    put(NODE + 16, &(PARAMS + EP).to_le_bytes());
    // image_info_t: header, base, size, maximum size.
    put(IMAGE, &header(PARAM_IMAGE_BINARY, VERSION_2, 24, 0));
    put(IMAGE + 8, &kernel.to_le_bytes());
    let size = u32::try_from(size).expect("the kernel is under 4 GiB");
    put(IMAGE + 16, &size.to_le_bytes());
    put(IMAGE + 20, &size.to_le_bytes());
    // entry_point_info_t: header, pc, spsr, then x0-x7 for the kernel.
    put(EP, &header(PARAM_EP, VERSION_2, 88, EP_NON_SECURE));
    put(EP + 8, &kernel.to_le_bytes());
    put(EP + 16, &SPSR_EL2H_MASKED.to_le_bytes());
    put(EP + 24, &dtb.to_le_bytes());
    out
}

/// The table, then each entry's data. Offsets are from the table's start.
///
/// ```text
/// magic [8] | total u64 | entry u64 | args [u64; 4] | count u64
/// count x { kind u32, crc u32, dest u64, offset u64, len u64, dest_len u64 }
/// data...
/// ```
fn table(entry: u64, args: [u64; 4], entries: &[Entry]) -> Vec<u8> {
    const HEAD: usize = 8 * 8;
    const ENTRY: usize = 40;
    let base = (HEAD + ENTRY * entries.len()).next_multiple_of(16);
    let mut head = Vec::new();
    let mut body = Vec::new();
    for e in entries {
        head.extend_from_slice(&e.kind.to_le_bytes());
        head.extend_from_slice(&e.crc.to_le_bytes());
        head.extend_from_slice(&e.dest.to_le_bytes());
        head.extend_from_slice(&((base + body.len()) as u64).to_le_bytes());
        head.extend_from_slice(&(e.data.len() as u64).to_le_bytes());
        head.extend_from_slice(&e.dest_len.to_le_bytes());
        body.extend_from_slice(&e.data);
        body.resize(body.len().next_multiple_of(16), 0);
    }
    let total = base + body.len();
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&(total as u64).to_le_bytes());
    out.extend_from_slice(&entry.to_le_bytes());
    for a in args {
        out.extend_from_slice(&a.to_le_bytes());
    }
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    out.extend(head);
    out.resize(out.len().next_multiple_of(16), 0);
    out.extend(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_every_serial_console_rate() {
        assert_eq!(
            with_baud("console=ttyFIQ0,1500000 rdinit=/init loglevel=7", 115_200),
            "console=ttyFIQ0,115200 rdinit=/init loglevel=7 earlycon=uart8250,mmio32,0xfe660000,115200n8,24000000"
        );
        assert_eq!(
            with_baud("console=ttyS2 quiet earlycon", 9600),
            "console=ttyS2,9600 quiet earlycon"
        );
    }

    #[test]
    fn reads_the_gzip_trailer() {
        use std::io::Write;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(b"hello hello hello").unwrap();
        let gz = enc.finish().unwrap();
        let g = Gzip::parse(&gz).unwrap();
        assert_eq!(g.size, 17);
        let mut crc = flate2::Crc::new();
        crc.update(b"hello hello hello");
        assert_eq!(g.crc, crc.sum());
        let mut out = Vec::new();
        flate2::read::DeflateDecoder::new(&gz[g.deflate])
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, b"hello hello hello");
    }

    #[test]
    fn lays_out_bl_params_as_tf_a_reads_them() {
        let p = bl_params(KERNEL, 0x100_0000, DTB);
        let u64_at = |i: usize| u64::from_le_bytes(p[i..i + 8].try_into().unwrap());
        assert_eq!(p[..2], [PARAM_BL_PARAMS, VERSION_2]);
        assert_eq!(u64_at(8), PARAMS + 0x10);
        assert_eq!(u32::from_le_bytes(p[0x10..0x14].try_into().unwrap()), 5);
        assert_eq!(u64_at(0x28), 0, "one node");
        assert_eq!(u64_at(0x60 + 8), KERNEL, "pc");
        assert_eq!(u64_at(0x60 + 24), DTB, "x0");
        assert_eq!(p[0x60 + 4..0x60 + 8], [1, 0, 0, 0], "non-secure");
    }

    #[test]
    fn table_offsets_point_at_each_entry() {
        let entries = [
            copy(0x100, vec![1; 5], String::new()),
            copy(0x200, vec![2; 20], String::new()),
        ];
        let t = table(0x4_0000, [1, 2, 3, 4], &entries);
        let u64_at = |i: usize| {
            usize::try_from(u64::from_le_bytes(t[i..i + 8].try_into().unwrap())).unwrap()
        };
        assert_eq!(&t[..8], MAGIC);
        assert_eq!(u64_at(8), t.len());
        assert_eq!(u64_at(56), 2);
        for (i, e) in entries.iter().enumerate() {
            let at = 64 + 40 * i;
            let (off, len) = (u64_at(at + 16), u64_at(at + 24));
            assert_eq!(&t[off..off + len], &e.data[..]);
            assert_eq!(off % 16, 0);
        }
    }

    #[test]
    fn adds_memory_chosen_and_the_fiq_rate() {
        let mut f = Fdt {
            reserved: vec![],
            boot_cpuid: 0,
            root: fdt::Node::default(),
        };
        f.root.set("#address-cells", fdt::cells(&[2]));
        f.root.set("#size-cells", fdt::cells(&[2]));
        f.node("/fiq-debugger")
            .set("compatible", fdt::string("rockchip,fiq-debugger"));
        let out = patch_dtb(
            &f.to_bytes(),
            "console=ttyFIQ0,115200",
            (0x100, 0x200),
            0x20_0000,
            115_200,
        )
        .unwrap();
        let mut back = Fdt::parse(&out).unwrap();
        assert_eq!(back.reserved, [(0, 0x20_0000)]);
        assert_eq!(
            back.node("/fiq-debugger").prop("rockchip,baudrate"),
            Some(&fdt::cells(&[115_200])[..])
        );
        assert_eq!(
            back.node("/chosen").prop("linux,initrd-end"),
            Some(&[0, 0, 0, 0, 0, 0, 2, 0][..])
        );
        assert_eq!(
            back.node("/memory").prop("reg"),
            Some(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0, 0, 0][..])
        );
    }
}
