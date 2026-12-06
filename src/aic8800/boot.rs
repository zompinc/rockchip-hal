//! Downloads and starts the AIC8800D80's firmware through its boot ROM, in
//! the order Linux's `aic8800_bsp` uses for a U02 or U03 chip:
//!
//! 1. The Bluetooth patch stage, which Linux always runs on the D80: the
//!    patch table file says where the `adid` and `patch` files and any
//!    extra patches go, and lists words to write afterwards.
//! 1. The Wi-Fi firmware, copied to [`WIFI_ADDR`], then a short list of
//!    configuration words in a table the firmware points to.
//! 1. Starting it at [`WIFI_ADDR`].
//!
//! The firmware files come from Radxa's package (`scripts/fetch-aic-firmware.sh`)
//! and are not part of this crate.

use super::{Aic8800, Error, START_APP_AUTO};

/// Where the Wi-Fi firmware goes and starts (Linux's `RAM_FMAC_FW_ADDR`).
pub const WIFI_ADDR: u32 = 0x0012_0000;

/// Where the `adid` and `patch` files go on a U02 or U03 chip, unless the
/// patch table says otherwise.
const DEFAULT_ADID_ADDR: u32 = 0x0020_1940;
const DEFAULT_PATCH_ADDR: u32 = 0x0020_B43C;

/// The patch table file's first 16 bytes start with this.
const TABLE_TAG: &[u8] = b"AICBT_PT_TAG";

/// Patch table record types.
pub mod kind {
    /// Addresses for the patch files and the extra patches.
    pub const INF: u32 = 0;
    /// Bluetooth settings, whose values the host fills in.
    pub const BTMODE: u32 = 3;
    /// After its words, wait 100 ms.
    pub const PWRON: u32 = 4;
    /// A version string, not words to write.
    pub const VER: u32 = 6;
    /// From here up, records have no data (Linux: "Temp Workaround").
    pub const NO_DATA: u32 = 1000;
}

/// How many pairs of an INF record describe the patch files; one more gives
/// the number of extra patches, and then come (id, address) pairs.
const INF_BASE_PAIRS: usize = 4;

/// The values Linux puts in a BTMODE record's first nine pairs for a D80:
/// no hardware info (flag, then -1), mode 0, Bluetooth only with no external
/// antenna switch (5), over the UART (2) at 1.5 Mbaud with flow control,
/// no low-power mode, TX power level `0x6F2F`.
pub const BTMODE_VALUES: [u32; 9] = [1, 0xFFFF_FFFF, 0, 5, 2, 1_500_000, 1, 0, 0x6F2F];

/// The Wi-Fi configuration Linux writes for a D80 with Radxa's build, as
/// offsets from the firmware's configuration base and values: 2.4 GHz
/// only, A-MSDU receive, and user flags (power offset covers calibration).
const WIFI_CONFIG: [(u32, u32); 3] = [(0xB4, 0xF301_0000), (0x170, 0x0100_000A), (0x188, 1)];

/// The firmware files for a U02 or U03 D80.
pub struct Firmware<'a> {
    /// `fw_patch_table_8800d80_u02.bin`.
    pub table: &'a [u8],
    /// `fw_adid_8800d80_u02.bin`.
    pub adid: &'a [u8],
    /// `fw_patch_8800d80_u02.bin`.
    pub patch: &'a [u8],
    /// `fw_patch_8800d80_u02_ext<n>.bin`, indexed by n.
    pub ext: &'a [&'a [u8]],
    /// `fmacfw_8800d80_u02.bin`.
    pub wifi: &'a [u8],
}

/// What can stop the boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootError {
    /// Talking to the chip failed (the step names what it was doing).
    Chip(&'static str, Error),
    /// The patch table does not parse.
    BadTable,
    /// The patch table asks for an extra patch file not given (its id).
    MissingExtPatch(u32),
}

/// One record of the patch table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record<'a> {
    /// Its type ([`kind`]).
    pub kind: u32,
    /// Its (address, value) pairs, 8 bytes each.
    pub pairs: &'a [u8],
}

impl Record<'_> {
    /// How many pairs it has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pairs.len() / 8
    }

    /// Whether it has none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// Pair `i`.
    #[must_use]
    pub fn pair(&self, i: usize) -> Option<(u32, u32)> {
        Some((
            super::word(self.pairs, 2 * i)?,
            super::word(self.pairs, 2 * i + 1)?,
        ))
    }
}

/// The records of a patch table file, as Linux's `aicbt_patch_table_alloc`
/// splits it: a 16-byte tag, then records of a 16-byte name, a type word, a
/// pair count and the pairs (none for types from 1000).
#[derive(Debug, Clone)]
pub struct Records<'a> {
    rest: &'a [u8],
}

impl<'a> Records<'a> {
    /// The next record, `Ok(None)` at the end, or `Err` if the file is cut
    /// short.
    fn next_record(&mut self) -> Result<Option<Record<'a>>, ()> {
        if self.rest.is_empty() {
            return Ok(None);
        }
        let header = self.rest.get(..24).ok_or(())?;
        let kind = super::word(header, 4).ok_or(())?;
        let len = usize::try_from(super::word(header, 5).ok_or(())?).map_err(|_| ())?;
        let rest = &self.rest[24..];
        let (pairs, after) = if kind >= kind::NO_DATA {
            (&rest[..0], rest)
        } else {
            rest.split_at_checked(len.checked_mul(8).ok_or(())?)
                .ok_or(())?
        };
        self.rest = after;
        Ok(Some(Record { kind, pairs }))
    }
}

impl<'a> Iterator for Records<'a> {
    type Item = Record<'a>;

    fn next(&mut self) -> Option<Record<'a>> {
        self.next_record().ok().flatten()
    }
}

/// The records of a patch table file, or `None` if it does not start with
/// the tag or is cut short.
#[must_use]
pub fn parse_table(file: &[u8]) -> Option<Records<'_>> {
    if !file.get(..16)?.starts_with(TABLE_TAG) {
        return None;
    }
    let records = Records { rest: &file[16..] };
    let mut check = records.clone();
    while check.next_record().ok()?.is_some() {}
    Some(records)
}

/// Where the patch files go and which extra patches there are, from the
/// table's first record if it is an INF one (Linux's
/// `aicbt_patch_info_unpack`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchInfo<'a> {
    /// Where the `adid` file goes.
    pub adid_addr: u32,
    /// Where the `patch` file goes.
    pub patch_addr: u32,
    /// How many of the INF record's pairs are written with the others.
    pub inf_pairs: usize,
    /// (id, address) of each extra patch, 8 bytes each.
    pub ext: &'a [u8],
}

impl<'a> PatchInfo<'a> {
    /// Reads it from the table's records. `None` if the first record is not
    /// an INF one or is empty: Linux then fails too.
    #[must_use]
    pub fn from_table(mut records: impl Iterator<Item = Record<'a>>) -> Option<Self> {
        let inf = records
            .next()
            .filter(|r| r.kind == kind::INF && !r.is_empty())?;
        let value = |i: usize, default| inf.pair(i).map_or(default, |(_, v)| v);
        let mut ext: &[u8] = &[];
        if inf.len() > INF_BASE_PAIRS {
            let count = usize::try_from(inf.pair(INF_BASE_PAIRS)?.1).ok()?;
            ext = inf
                .pairs
                .get((INF_BASE_PAIRS + 1) * 8..)?
                .get(..count.checked_mul(8)?)?;
        }
        Some(Self {
            adid_addr: value(0, DEFAULT_ADID_ADDR),
            patch_addr: value(1, DEFAULT_PATCH_ADDR),
            inf_pairs: inf.len().min(INF_BASE_PAIRS),
            ext,
        })
    }
}

/// The (address, value) words the table has written after the patch files,
/// in order, as Linux's `aicbt_patch_table_load`: every record's pairs
/// (only the first [`PatchInfo::inf_pairs`] of the INF record), with a
/// BTMODE record's values replaced by [`BTMODE_VALUES`], and VER records
/// skipped. The `bool` says to wait 100 ms after the word (end of PWRON).
pub fn table_writes<'a>(
    records: impl Iterator<Item = Record<'a>>,
    info: PatchInfo<'a>,
) -> impl Iterator<Item = (u32, u32, bool)> {
    records
        .enumerate()
        .filter(|(_, r)| r.kind != kind::VER)
        .flat_map(move |(index, r)| {
            let count = if index == 0 { info.inf_pairs } else { r.len() };
            (0..count).filter_map(move |i| {
                let (addr, mut value) = r.pair(i)?;
                if r.kind == kind::BTMODE {
                    value = *BTMODE_VALUES.get(i).unwrap_or(&value);
                }
                Some((addr, value, r.kind == kind::PWRON && i + 1 == count))
            })
        })
}

/// Downloads and starts the firmware. `progress` is called with a short
/// note at each stage. Returns the start-app status word.
///
/// # Errors
///
/// See [`BootError`].
pub fn boot(
    chip: &mut Aic8800<'_, '_>,
    fw: &Firmware<'_>,
    mut progress: impl FnMut(&str, u32),
) -> Result<u32, BootError> {
    let step = |name| move |e| BootError::Chip(name, e);
    let records = parse_table(fw.table).ok_or(BootError::BadTable)?;
    let info = PatchInfo::from_table(records.clone()).ok_or(BootError::BadTable)?;

    progress("adid", info.adid_addr);
    chip.upload(info.adid_addr, fw.adid).map_err(step("adid"))?;
    progress("patch", info.patch_addr);
    chip.upload(info.patch_addr, fw.patch)
        .map_err(step("patch"))?;
    for i in 0..info.ext.len() / 8 {
        let id = super::word(info.ext, 2 * i).unwrap_or(0);
        let addr = super::word(info.ext, 2 * i + 1).unwrap_or(0);
        let file = usize::try_from(id)
            .ok()
            .and_then(|n| fw.ext.get(n))
            .ok_or(BootError::MissingExtPatch(id))?;
        progress("extra patch", addr);
        chip.upload(addr, file).map_err(step("extra patch"))?;
    }
    let mut count = 0;
    for (addr, value, wait) in table_writes(records, info) {
        chip.mem_write(addr, value).map_err(step("patch table"))?;
        count += 1;
        if wait {
            crate::timer::delay_us(100_000);
        }
    }
    progress("patch table words", count);

    progress("wifi", WIFI_ADDR);
    chip.upload(WIFI_ADDR, fw.wifi).map_err(step("wifi"))?;
    configure_wifi(chip, &mut progress).map_err(step("wifi config"))?;
    progress("start", WIFI_ADDR);
    chip.start_app(WIFI_ADDR, START_APP_AUTO)
        .map_err(step("start"))
}

/// Linux's `aicwifi_patch_config_8800d80`: the firmware holds, at fixed
/// offsets, the address of its configuration base, of a patch descriptor and
/// of a buffer for (address, value) pairs; fill the pairs in and describe
/// them.
fn configure_wifi(
    chip: &mut Aic8800<'_, '_>,
    progress: &mut impl FnMut(&str, u32),
) -> Result<(), Error> {
    let config_base = chip.mem_read(WIFI_ADDR + 0x198)?;
    let descriptor = chip.mem_read(WIFI_ADDR + 0x1A0)?;
    let version = chip.mem_read(WIFI_ADDR + 0x1C)?;
    progress("wifi firmware version", version);
    let pairs = if version > 0x0609_0100 {
        chip.mem_read(WIFI_ADDR + 0x1A4)?
    } else {
        0x0016_F800
    };
    chip.mem_write(descriptor, 0x4843_5450)?; // "PTCH"
    chip.mem_write(descriptor + 8, 0x5054_4348)?; // "HCTP"
    chip.mem_write(descriptor + 4, pairs)?;
    #[expect(clippy::cast_possible_truncation, reason = "three pairs")]
    chip.mem_write(descriptor + 0xC, WIFI_CONFIG.len() as u32)?;
    for ((offset, value), at) in WIFI_CONFIG.into_iter().zip((pairs..).step_by(8)) {
        chip.mem_write(at, config_base + offset)?;
        chip.mem_write(at + 4, value)?;
    }
    // No code blocks to copy: block_size[0..4] = 0.
    for i in 0..4 {
        chip.mem_write(descriptor + 0x30 + 4 * i, 0)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(out: &mut [u8], at: &mut usize, kind: u32, pairs: &[(u32, u32)]) {
        let mut put = |bytes: &[u8]| {
            out[*at..*at + bytes.len()].copy_from_slice(bytes);
            *at += bytes.len();
        };
        put(b"name\0\0\0\0\0\0\0\0\0\0\0\0");
        put(&kind.to_le_bytes());
        put(&u32::try_from(pairs.len()).unwrap().to_le_bytes());
        for (a, v) in pairs {
            put(&a.to_le_bytes());
            put(&v.to_le_bytes());
        }
    }

    /// A made-up table: INF with one extra patch, a BTMODE record, a VER
    /// record, a PWRON record and a type-1000 record with a stray count.
    fn table(out: &mut [u8; 512]) -> usize {
        out[..16].copy_from_slice(b"AICBT_PT_TAG\0\0\0\0");
        let mut at = 16;
        record(
            out,
            &mut at,
            kind::INF,
            &[
                (0xA0, 0x1000),
                (0xA4, 0x2000),
                (0xA8, 0),
                (0xAC, 0),
                (0xB0, 1),
                (0, 0x3000),
            ],
        );
        record(out, &mut at, kind::BTMODE, &[(0xC0, 7), (0xC4, 7)]);
        record(out, &mut at, kind::VER, &[(0x7631, 0)]);
        record(out, &mut at, kind::PWRON, &[(0xD0, 1), (0xD4, 2)]);
        out[at..at + 16].fill(0);
        out[at + 16..at + 20].copy_from_slice(&1000u32.to_le_bytes());
        out[at + 20..at + 24].copy_from_slice(&5u32.to_le_bytes());
        at + 24
    }

    #[test]
    fn reads_the_patch_info() {
        let mut buf = [0; 512];
        let len = table(&mut buf);
        let records = parse_table(&buf[..len]).unwrap();
        assert_eq!(records.clone().count(), 5);
        let info = PatchInfo::from_table(records).unwrap();
        assert_eq!(
            (info.adid_addr, info.patch_addr, info.inf_pairs),
            (0x1000, 0x2000, 4)
        );
        assert_eq!(info.ext, [0, 0, 0, 0, 0, 0x30, 0, 0]);
    }

    #[test]
    fn lists_the_table_writes_as_linux() {
        let mut buf = [0; 512];
        let len = table(&mut buf);
        let records = parse_table(&buf[..len]).unwrap();
        let info = PatchInfo::from_table(records.clone()).unwrap();
        let writes: [_; 8] = core::array::from_fn({
            let mut w = table_writes(records, info);
            move |_| w.next().unwrap()
        });
        assert_eq!(
            writes,
            [
                (0xA0, 0x1000, false),
                (0xA4, 0x2000, false),
                (0xA8, 0, false),
                (0xAC, 0, false),
                (0xC0, 1, false),
                (0xC4, 0xFFFF_FFFF, false),
                (0xD0, 1, false),
                (0xD4, 2, true),
            ]
        );
    }

    #[test]
    fn rejects_bad_tables() {
        let mut buf = [0; 512];
        let len = table(&mut buf);
        assert!(parse_table(&buf[..len - 1]).is_none());
        buf[0] = b'X';
        assert!(parse_table(&buf[..len]).is_none());
    }
}
