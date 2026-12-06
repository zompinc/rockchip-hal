//! The Rockchip boot ROM's MaskROM mode over USB, as far as `rockchip-run`
//! needs it: upload code and have the boot ROM run it.
//!
//! In MaskROM mode the boot ROM takes code in vendor control transfers
//! (`bRequest` 0x0C) of up to 4 KiB each. `wIndex` says what the code is: 0x471
//! for the first stage, which it loads into the system SRAM and calls
//! (normally Rockchip's DDR init blob), and 0x472 for the second, which it
//! loads into DRAM. The code is followed by a big-endian CRC-16/CCITT of it.
//! The RK3566's boot ROM takes the code as is; older chips want it
//! RC4-scrambled with a fixed key. Follows xrock's `rock_maskrom_upload_memory`
//! (github.com/xboot/xrock, MIT).

use std::time::Duration;

use nusb::{
    MaybeFuture,
    transfer::{ControlOut, ControlType, Recipient, TransferError},
};

/// Rockchip's USB vendor id.
pub const VID: u16 = 0x2207;
/// The RK3566's and RK3568's boot ROM device.
pub const PID_RK356X: u16 = 0x350A;

/// `wIndex` for code the boot ROM loads into SRAM and calls.
pub const CODE_SRAM: u16 = 0x471;
/// `wIndex` for code the boot ROM loads at the start of DRAM and calls, once
/// code sent with [`CODE_SRAM`] has set up DRAM and returned.
pub const CODE_DRAM: u16 = 0x472;

const REQUEST: u8 = 0x0C;
const CHUNK: usize = 4096;
const USB_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the last transfer may wait for the code to return.
const RETURN_TIMEOUT: Duration = Duration::from_secs(2);
/// [`MaskRom::ping`]'s program: `b 1f; 1: ret`, so it returns whether the boot
/// ROM enters it at its first word or, as the RK3566's does, the next.
const PING: [u8; 8] = [0x01, 0x00, 0x00, 0x14, 0xC0, 0x03, 0x5F, 0xD6];
/// An idle boot ROM runs [`PING`] and ends the transfer in about 10 ms.
const PING_TIMEOUT: Duration = Duration::from_millis(500);

type Result<T> = std::result::Result<T, String>;

/// Whether `device` is the boot ROM in MaskROM mode, rather than a loader
/// (such as Rockchip's usbplug) answering with the same ids: the boot ROM
/// reports an even `bcdUSB`, as rkdeveloptool's `RKScan` tells them apart.
fn is_maskrom(device: &nusb::DeviceInfo) -> bool {
    device.vendor_id() == VID && device.product_id() == PID_RK356X && device.usb_version() & 1 == 0
}

/// Whether a MaskROM device is on the bus.
pub fn present() -> bool {
    nusb::list_devices()
        .wait()
        .is_ok_and(|mut devices| devices.any(|d| is_maskrom(&d)))
}

/// CRC-16/CCITT (polynomial 0x1021, no reflection), continuing from `crc`.
fn crc16(mut crc: u16, data: &[u8]) -> u16 {
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x1021
            };
        }
    }
    crc
}

/// The bytes to send for `code`, and whether the boot ROM then needs one more
/// 1-byte transfer to see the end.
///
/// The boot ROM takes a transfer shorter than 4 KiB as the last one, so the
/// code and its CRC must not end exactly on a 4 KiB boundary. Code one byte
/// short of a boundary gets a zero byte of padding first, so the CRC alone
/// spills into a short last transfer. Code two bytes short ends on the
/// boundary with its CRC, so a lone zero byte follows.
fn frame(code: &[u8]) -> (Vec<u8>, bool) {
    let mut data = code.to_vec();
    let mut trailer = false;
    match data.len() % CHUNK {
        r if r == CHUNK - 1 => data.push(0),
        r if r == CHUNK - 2 => trailer = true,
        _ => {}
    }
    let crc = crc16(0xFFFF, &data);
    data.extend_from_slice(&crc.to_be_bytes());
    (data, trailer)
}

/// An open MaskROM device.
pub struct MaskRom {
    interface: nusb::Interface,
}

impl MaskRom {
    /// Opens the first MaskROM device.
    pub fn open() -> Result<Self> {
        let info = nusb::list_devices()
            .wait()
            .map_err(|e| format!("listing USB devices: {e}"))?
            .find(is_maskrom)
            .ok_or("no RK356x MaskROM device (2207:350a) on USB")?;
        let device = info.open().wait().map_err(|e| {
            format!(
                "opening the MaskROM device: {e} (on Windows it needs the WinUSB driver: \
                 bind it once with Zadig)"
            )
        })?;
        // Windows sends control transfers through a claimed interface, so
        // claim one on every platform.
        let interface = device
            .claim_interface(0)
            .wait()
            .map_err(|e| format!("claiming the MaskROM interface: {e}"))?;
        Ok(Self { interface })
    }

    /// Uploads `code` for the boot ROM to load and run; `kind` is the
    /// `wIndex` code, [`CODE_SRAM`] so far.
    ///
    /// The boot ROM calls the code before it ends the last transfer, so the
    /// transfer only completes once the code returns, as Rockchip's DDR blob
    /// does. Returns whether it did: `false` means the program is still
    /// running, which is normal for one that never returns.
    pub fn upload(&mut self, kind: u16, code: &[u8]) -> Result<bool> {
        self.upload_within(kind, code, RETURN_TIMEOUT)
    }

    /// Whether the boot ROM is ready for code: it runs a program that only
    /// returns. It stays on USB while a program it called runs, and after a
    /// reset that left USB powered it takes uploads but runs none, so being
    /// on USB proves nothing. An idle boot ROM takes further programs after
    /// this one, as after the DDR blob. A failed transfer means "not ready".
    pub fn ping(&mut self) -> bool {
        self.upload_within(CODE_SRAM, &PING, PING_TIMEOUT)
            .unwrap_or(false)
    }

    fn upload_within(&mut self, kind: u16, code: &[u8], wait: Duration) -> Result<bool> {
        let (mut data, trailer) = frame(code);
        let last = if trailer {
            vec![0]
        } else {
            let start = (data.len() - 1) / CHUNK * CHUNK;
            data.split_off(start)
        };
        for chunk in data.chunks(CHUNK) {
            self.send(kind, chunk, USB_TIMEOUT).map_err(describe)?;
        }
        // A transfer that ends at the time limit has not returned, whatever
        // it reports: on Windows one whose data all went reports success.
        let start = std::time::Instant::now();
        match self.send(kind, &last, wait) {
            Ok(()) => Ok(start.elapsed() < wait * 9 / 10),
            Err(TransferError::Cancelled) => Ok(false),
            Err(e) => Err(describe(e)),
        }
    }

    fn send(
        &mut self,
        kind: u16,
        data: &[u8],
        timeout: Duration,
    ) -> std::result::Result<(), TransferError> {
        self.interface
            .control_out(
                ControlOut {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request: REQUEST,
                    value: 0,
                    index: kind,
                    data,
                },
                timeout,
            )
            .wait()
    }
}

fn describe(e: TransferError) -> String {
    format!("USB control transfer to the boot ROM: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_is_a_branch_then_ret() {
        let words: Vec<u32> = PING
            .chunks(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        // B with imm26 = 1 (one word on), then RET (to x30).
        assert_eq!(words, [0x1400_0001, 0xD65F_03C0]);
    }

    #[test]
    fn crc_matches_ccitt_false_check_value() {
        assert_eq!(crc16(0xFFFF, b"123456789"), 0x29B1);
    }

    #[test]
    fn crc_follows_the_code_big_endian() {
        let (data, trailer) = frame(b"123456789");
        assert_eq!(&data[..9], b"123456789");
        assert_eq!(&data[9..], &[0x29, 0xB1]);
        assert!(!trailer);
    }

    #[test]
    fn code_one_short_of_a_boundary_is_padded() {
        let (data, trailer) = frame(&[0xAA; CHUNK - 1]);
        assert_eq!(data.len(), CHUNK + 2);
        assert_eq!(data[CHUNK - 1], 0);
        assert!(!trailer);
    }

    #[test]
    fn code_two_short_of_a_boundary_gets_a_trailer() {
        let (data, trailer) = frame(&[0xAA; 2 * CHUNK - 2]);
        assert_eq!(data.len(), 2 * CHUNK);
        assert!(trailer);
    }

    #[test]
    fn code_on_a_boundary_ends_in_a_short_transfer() {
        let (data, trailer) = frame(&[0xAA; CHUNK]);
        assert_eq!(data.len() % CHUNK, 2);
        assert!(!trailer);
    }
}
