//! An SD card image the boot ROM boots on its own: Rockchip's "RKNS" boot
//! header (version 2, as U-Boot's `tools/rkcommon.c` writes it for the
//! RK3568, whose boot ROM the RK3566 shares) at sector 64, then the DDR
//! init blob and the program.
//!
//! The boot ROM reads the header, runs the first image (the DDR blob) in
//! SRAM, which returns once DRAM works, then loads the second at the start
//! of DRAM and jumps to it: what MaskROM mode does over USB, so a program
//! linked with `link-dram.x` runs either way. Each image is padded to
//! 2 KiB and carries a SHA-256 hash, and so does the header.
//!
//! The image starts at sector 0 and its first 64 sectors are zeros, so
//! writing it also clears the card's partition table: the boot ROM needs
//! none.

use sha2::{Digest, Sha256};

/// Where the boot ROM looks for the header.
const HEADER_SECTOR: usize = 64;
const SECTOR: usize = 512;
/// The header, four sectors; the first image follows it.
const HEADER_BYTES: usize = 4 * SECTOR;
/// Images are padded to this.
const ALIGN: usize = 2048;
const MAGIC: &[u8; 4] = b"RKNS";
/// The header's bytes covered by its own hash, in words.
const HASHED_WORDS: usize = 384;
/// The images' hash: SHA-256.
const HASH_SHA256: u32 = 1;
/// Where the image entries start in the header, and each one's size.
const ENTRIES: usize = 120;
const ENTRY_BYTES: usize = 88;
/// An image's hash, within its entry.
const ENTRY_HASH: usize = 24;
/// "Load where the boot ROM's default for this image is".
const DEFAULT_ADDRESS: u32 = 0xFFFF_FFFF;

/// The card image for `ddr` (the DDR init blob) then `program`.
pub fn build(ddr: &[u8], program: &[u8]) -> Result<Vec<u8>, String> {
    let mut idblock = vec![0u8; HEADER_BYTES];
    idblock[..4].copy_from_slice(MAGIC);
    let size_and_count = (2u32 << 16) | u32::try_from(HASHED_WORDS).unwrap_or(0);
    put(&mut idblock, 8, size_and_count);
    put(&mut idblock, 12, HASH_SHA256);
    let mut sector = HEADER_BYTES / SECTOR;
    for (index, image) in [ddr, program].into_iter().enumerate() {
        let padded = image.len().div_ceil(ALIGN) * ALIGN;
        let sectors = padded / SECTOR;
        let fields = u16::try_from(sectors)
            .ok()
            .zip(u16::try_from(sector).ok())
            .ok_or_else(|| format!("image {index} of {} bytes is too large", image.len()))?;
        let mut data = image.to_vec();
        data.resize(padded, 0);
        let entry = ENTRIES + index * ENTRY_BYTES;
        put(
            &mut idblock,
            entry,
            (u32::from(fields.0) << 16) | u32::from(fields.1),
        );
        put(&mut idblock, entry + 4, DEFAULT_ADDRESS);
        put(
            &mut idblock,
            entry + 12,
            u32::try_from(index + 1).unwrap_or(0),
        );
        idblock[entry + ENTRY_HASH..entry + ENTRY_HASH + 32]
            .copy_from_slice(&Sha256::digest(&data));
        idblock.extend_from_slice(&data);
        sector += sectors;
    }
    let hashed = HASHED_WORDS * 4;
    let hash = Sha256::digest(&idblock[..hashed]);
    idblock[hashed..hashed + 32].copy_from_slice(&hash);
    let mut card = vec![0u8; HEADER_SECTOR * SECTOR];
    card.extend_from_slice(&idblock);
    // Whole sectors, for a raw write.
    card.resize(card.len().div_ceil(SECTOR) * SECTOR, 0);
    Ok(card)
}

fn put(buffer: &mut [u8], at: usize, value: u32) {
    buffer[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(buffer: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(buffer[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn lays_out_and_hashes_both_images() {
        let ddr = vec![0xAA; 3000];
        let program = vec![0x55; 5000];
        let card = build(&ddr, &program).unwrap();
        let header = &card[HEADER_SECTOR * SECTOR..];
        assert_eq!(&header[..4], MAGIC);
        assert_eq!(get(header, 8), (2 << 16) | 0x180);
        assert_eq!(get(header, 12), 1);
        // 3000 bytes pad to 4096, eight sectors, after the four of the
        // header; 5000 pad to 6144, twelve.
        assert_eq!(get(header, ENTRIES), (8 << 16) | 4);
        assert_eq!(get(header, ENTRIES + ENTRY_BYTES), (12 << 16) | 0xC);
        for (index, (image, offset, sectors)) in
            [(&ddr, 4, 8), (&program, 12, 12)].into_iter().enumerate()
        {
            let data = &header[offset * SECTOR..(offset + sectors) * SECTOR];
            assert_eq!(&data[..image.len()], image.as_slice(), "image {index}");
            let entry = ENTRIES + index * ENTRY_BYTES;
            assert_eq!(get(header, entry + 4), DEFAULT_ADDRESS);
            assert_eq!(get(header, entry + 12), u32::try_from(index).unwrap() + 1);
            assert_eq!(
                &header[entry + ENTRY_HASH..entry + ENTRY_HASH + 32],
                Sha256::digest(data).as_slice(),
                "image {index}'s hash"
            );
        }
        assert_eq!(
            &header[1536..1568],
            Sha256::digest(&header[..1536]).as_slice()
        );
        assert_eq!(card.len(), (64 + 24) * SECTOR);
        assert!(card[..HEADER_SECTOR * SECTOR].iter().all(|&b| b == 0));
    }
}
