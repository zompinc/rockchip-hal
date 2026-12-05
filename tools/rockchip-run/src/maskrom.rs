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
    transfer::{ControlOut, ControlType, Recipient},
};

/// Rockchip's USB vendor id.
pub const VID: u16 = 0x2207;
/// The RK3566's and RK3568's boot ROM device.
pub const PID_RK356X: u16 = 0x350A;

/// `wIndex` for code the boot ROM loads into SRAM and calls.
pub const CODE_SRAM: u16 = 0x471;

const REQUEST: u8 = 0x0C;
const CHUNK: usize = 4096;
const USB_TIMEOUT: Duration = Duration::from_secs(5);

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
    pub fn upload(&mut self, kind: u16, code: &[u8]) -> Result<()> {
        let (data, trailer) = frame(code);
        for chunk in data.chunks(CHUNK) {
            self.send(kind, chunk)?;
        }
        if trailer {
            self.send(kind, &[0])?;
        }
        Ok(())
    }

    fn send(&mut self, kind: u16, data: &[u8]) -> Result<()> {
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
                USB_TIMEOUT,
            )
            .wait()
            .map_err(|e| format!("USB control transfer to the boot ROM: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
