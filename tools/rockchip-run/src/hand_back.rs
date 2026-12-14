//! Asking a running program for the loader, as rockchip-hal's
//! `src/usb/hand_back.rs` defines it: a vendor request to a vendor
//! interface on the program's own USB device, which Windows binds to `WinUSB`
//! through Microsoft OS 2.0 descriptors. The program then stops and goes
//! back to the loader, which waits for the PC. Copied, since the library
//! builds only for the board; change both together.

use std::time::Duration;

use nusb::{
    MaybeFuture,
    transfer::{ControlOut, ControlType, Recipient},
};

use crate::{Result, loader};

/// The request, with no data.
const HAND_BACK: u8 = 0x01;
/// Vendor specific.
const CLASS_VENDOR: u8 = 0xFF;
const TIMEOUT: Duration = Duration::from_secs(1);

/// The board's device and its hand-back interface, if a program with one
/// is on USB.
fn find() -> Option<(nusb::DeviceInfo, u8)> {
    nusb::list_devices().wait().ok()?.find_map(|d| {
        if d.vendor_id() != loader::VID || d.product_id() != loader::PID {
            return None;
        }
        let number = d
            .interfaces()
            .find(|i| i.class() == CLASS_VENDOR)?
            .interface_number();
        Some((d, number))
    })
}

/// Asks the program on USB, if it has a hand-back interface, to go back to
/// the loader: whether one was asked.
///
/// # Errors
///
/// If there is one, and the request fails.
pub fn request() -> Result<bool> {
    let Some((info, number)) = find() else {
        return Ok(false);
    };
    let what = |e: &dyn std::fmt::Display| format!("asking the program for the loader: {e}");
    let device = info.open().wait().map_err(|e| what(&e))?;
    let interface = device
        .claim_interface(number)
        .wait()
        .map_err(|e| what(&e))?;
    interface
        .control_out(
            ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Interface,
                request: HAND_BACK,
                value: 0,
                index: u16::from(number),
                data: &[],
            },
            TIMEOUT,
        )
        .wait()
        .map_err(|e| what(&e))?;
    Ok(true)
}
