//! A USB serial port (CDC-ACM), as usb-drivers' DWC3 driver carries it: the
//! board's own identity, `1209:0010` (a pid.codes test ID), with only the
//! serial port in its configuration.
//!
//! Adapted from ferrix's `ferrix-usb-device` `acm.rs` (MIT, Copyright the
//! ferrix authors), whose chapter 9 state ([`Standard`]) and line coding it
//! reuses: the descriptors here are the same ACM function without the adb
//! interface, under this crate's identity.

use dwc3_device::usb_function::{
    EndpointInfo, Function, Reply, Setup, Speed, Status, TransferKind,
    acm::LineCoding,
    setup::{
        CONFIGURATION, DEVICE, DEVICE_QUALIFIER, ENDPOINT, INTERFACE, INTERFACE_ASSOCIATION,
        RECIPIENT_INTERFACE, TYPE_CLASS, TYPE_STANDARD,
    },
    standard::{Descriptors, Standard, State},
};

/// pid.codes' vendor ID, for open-source projects.
pub const VENDOR: u16 = 0x1209;
/// One of pid.codes' test product IDs (`0x0001` to `0x0010`), which any
/// project may use while it develops; ferrix uses `0x0001`, embassy's
/// examples `0x0001` to `0x0004`.
pub const PRODUCT: u16 = 0x0010;
/// `bcdDevice`.
const RELEASE: u16 = 0x0100;
/// String 1.
pub const MANUFACTURER_STRING: &str = "Zomp";
/// String 2.
pub const PRODUCT_STRING: &str = "rockchip-hal console";

/// The communication interface, which class requests go to.
pub const COMMUNICATION_INTERFACE: u8 = 0;
/// The data interface.
pub const DATA_INTERFACE: u8 = 1;
/// Notifications to the host (interrupt IN).
pub const NOTIFY_IN: u8 = 0x81;
/// Data from the host (bulk OUT).
pub const DATA_OUT: u8 = 0x02;
/// Data to the host (bulk IN).
pub const DATA_IN: u8 = 0x82;

const CONTROL_PACKET: u8 = 64;
const NOTIFY_PACKET: u16 = 16;
const HIGH_SPEED_BULK: u16 = 512;
const FULL_SPEED_BULK: u16 = 64;
/// 2^(9-1) microframes: 32 ms.
const HIGH_SPEED_NOTIFY_INTERVAL: u8 = 9;
/// 32 frames: 32 ms.
const FULL_SPEED_NOTIFY_INTERVAL: u8 = 32;

const SET_LINE_CODING: u8 = 0x20;
const GET_LINE_CODING: u8 = 0x21;
const SET_CONTROL_LINE_STATE: u8 = 0x22;

const CS_INTERFACE: u8 = 0x24;
const CLASS_COMMUNICATION: u8 = 0x02;
const SUBCLASS_ACM: u8 = 0x02;
/// AT commands (V.250): what Linux's `cdc_acm` matches, though none are sent.
const PROTOCOL_V250: u8 = 0x01;
const CLASS_DATA: u8 = 0x0A;
/// Line coding and control line state requests (PSTN 1.2 table 4).
const ACM_CAPABILITIES: u8 = 0x02;
/// Bus powered: this port also powers the board.
const ATTRIBUTES_BUS_POWERED: u8 = 0x80;
/// 500 mA, in units of 2 mA.
const MAX_POWER: u8 = 250;

const VENDOR_LOW: u8 = VENDOR.to_le_bytes()[0];
const VENDOR_HIGH: u8 = VENDOR.to_le_bytes()[1];
const PRODUCT_LOW: u8 = PRODUCT.to_le_bytes()[0];
const PRODUCT_HIGH: u8 = PRODUCT.to_le_bytes()[1];
const RELEASE_LOW: u8 = RELEASE.to_le_bytes()[0];
const RELEASE_HIGH: u8 = RELEASE.to_le_bytes()[1];

/// The device descriptor: a composite device whose function is described
/// by an interface association, so Windows binds `usbser` to it. The class
/// is in the interfaces, not here: the code for interface associations
/// (0xEF, 2, 1) is also a webcam's, and Android offered camera apps for the
/// loader at every power-up.
const DEVICE_DESCRIPTOR: [u8; 18] = [
    18,
    DEVICE,
    0x00,
    0x02, // bcdUSB 2.00
    0x00,
    0x00,
    0x00, // the class is the interfaces'
    CONTROL_PACKET,
    VENDOR_LOW,
    VENDOR_HIGH,
    PRODUCT_LOW,
    PRODUCT_HIGH,
    RELEASE_LOW,
    RELEASE_HIGH,
    1, // iManufacturer
    2, // iProduct
    3, // iSerialNumber
    1, // bNumConfigurations
];

/// The device qualifier: the same device at the other speed.
const QUALIFIER: [u8; 10] = [
    10,
    DEVICE_QUALIFIER,
    0x00,
    0x02,
    0x00,
    0x00,
    0x00,
    CONTROL_PACKET,
    1,
    0,
];

const CONFIGURATION_BYTES: usize = 75;

/// The configuration, with bulk packets of `bulk` bytes and notifications
/// every `interval`.
const fn configuration(bulk: u16, interval: u8) -> [u8; CONFIGURATION_BYTES] {
    let [bulk_low, bulk_high] = bulk.to_le_bytes();
    let [notify_low, notify_high] = NOTIFY_PACKET.to_le_bytes();
    #[allow(clippy::cast_possible_truncation, reason = "75 bytes")]
    let [total_low, total_high] = (CONFIGURATION_BYTES as u16).to_le_bytes();
    [
        // Configuration 1: two interfaces.
        9,
        CONFIGURATION,
        total_low,
        total_high,
        2,
        1,
        0,
        ATTRIBUTES_BUS_POWERED,
        MAX_POWER,
        // Interface association: interfaces 0 and 1 are one ACM function.
        8,
        INTERFACE_ASSOCIATION,
        COMMUNICATION_INTERFACE,
        2,
        CLASS_COMMUNICATION,
        SUBCLASS_ACM,
        PROTOCOL_V250,
        0,
        // Interface 0: communication, one endpoint.
        9,
        INTERFACE,
        COMMUNICATION_INTERFACE,
        0,
        1,
        CLASS_COMMUNICATION,
        SUBCLASS_ACM,
        PROTOCOL_V250,
        0,
        // Header: CDC 1.10.
        5,
        CS_INTERFACE,
        0x00,
        0x10,
        0x01,
        // Call management: none by the device, data interface 1.
        5,
        CS_INTERFACE,
        0x01,
        0x00,
        DATA_INTERFACE,
        // Abstract control management.
        4,
        CS_INTERFACE,
        0x02,
        ACM_CAPABILITIES,
        // Union: interface 0 controls interface 1.
        5,
        CS_INTERFACE,
        0x06,
        COMMUNICATION_INTERFACE,
        DATA_INTERFACE,
        // Notifications: interrupt IN.
        7,
        ENDPOINT,
        NOTIFY_IN,
        0x03,
        notify_low,
        notify_high,
        interval,
        // Interface 1: data, two endpoints.
        9,
        INTERFACE,
        DATA_INTERFACE,
        0,
        2,
        CLASS_DATA,
        0,
        0,
        0,
        // Bulk OUT.
        7,
        ENDPOINT,
        DATA_OUT,
        0x02,
        bulk_low,
        bulk_high,
        0,
        // Bulk IN.
        7,
        ENDPOINT,
        DATA_IN,
        0x02,
        bulk_low,
        bulk_high,
        0,
    ]
}

const fn endpoints(bulk: u16, interval: u8) -> [EndpointInfo; 3] {
    [
        EndpointInfo {
            address: NOTIFY_IN,
            kind: TransferKind::Interrupt,
            max_packet: NOTIFY_PACKET,
            interval,
        },
        EndpointInfo {
            address: DATA_OUT,
            kind: TransferKind::Bulk,
            max_packet: bulk,
            interval: 0,
        },
        EndpointInfo {
            address: DATA_IN,
            kind: TransferKind::Bulk,
            max_packet: bulk,
            interval: 0,
        },
    ]
}

const HIGH_SPEED_CONFIGURATION: [u8; CONFIGURATION_BYTES] =
    configuration(HIGH_SPEED_BULK, HIGH_SPEED_NOTIFY_INTERVAL);
const FULL_SPEED_CONFIGURATION: [u8; CONFIGURATION_BYTES] =
    configuration(FULL_SPEED_BULK, FULL_SPEED_NOTIFY_INTERVAL);
const HIGH_SPEED_ENDPOINTS: [EndpointInfo; 3] =
    endpoints(HIGH_SPEED_BULK, HIGH_SPEED_NOTIFY_INTERVAL);
const FULL_SPEED_ENDPOINTS: [EndpointInfo; 3] =
    endpoints(FULL_SPEED_BULK, FULL_SPEED_NOTIFY_INTERVAL);

/// The descriptors, with strings 1 to 3.
fn descriptors<'a>(strings: &'a [&'a str]) -> Descriptors<'a> {
    Descriptors {
        device: &DEVICE_DESCRIPTOR,
        qualifier: &QUALIFIER,
        full_speed: &FULL_SPEED_CONFIGURATION,
        high_speed: &HIGH_SPEED_CONFIGURATION,
        full_speed_endpoints: &FULL_SPEED_ENDPOINTS,
        high_speed_endpoints: &HIGH_SPEED_ENDPOINTS,
        strings,
    }
}

/// The serial port: chapter 9's state and the class's.
#[derive(Clone, Debug)]
pub struct SerialPort {
    standard: Standard,
    serial: &'static str,
    line_coding: LineCoding,
    /// `SET_CONTROL_LINE_STATE`'s `wValue`: bit 0 DTR, bit 1 RTS.
    lines: u16,
    /// Whether `SET_LINE_CODING`'s data stage is expected.
    expecting_coding: bool,
    /// Where `GET_LINE_CODING`'s answer is built.
    buffer: [u8; 7],
}

impl SerialPort {
    /// A port whose serial number string is `serial`: printable ASCII, as
    /// Windows keeps a port's COM number by it.
    #[must_use]
    pub const fn new(serial: &'static str) -> Self {
        Self {
            standard: Standard::new(),
            serial,
            line_coding: LineCoding::DEFAULT,
            lines: 0,
            expecting_coding: false,
            buffer: [0; 7],
        }
    }

    /// Whether the host has configured the device, so its endpoints run.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.standard.state() == State::Configured
    }

    /// DTR: a program on the host has the port open.
    #[must_use]
    pub const fn dtr(&self) -> bool {
        self.lines & 1 != 0
    }

    /// The line coding the host last set; nothing here depends on it.
    #[must_use]
    pub const fn line_coding(&self) -> LineCoding {
        self.line_coding
    }

    /// A class request: to the communication interface, once configured.
    fn class(&mut self, setup: Setup) -> Reply<'_> {
        if !self.is_configured()
            || setup.recipient() != RECIPIENT_INTERFACE
            || setup.index != u16::from(COMMUNICATION_INTERFACE)
        {
            return Reply::Stall;
        }
        match (setup.request, setup.is_in(), setup.length) {
            (SET_LINE_CODING, false, 7) => {
                self.expecting_coding = true;
                Reply::Out(7)
            }
            (GET_LINE_CODING, true, length) if length > 0 => {
                self.buffer = self.line_coding.bytes();
                let (head, _) = self.buffer.split_at(usize::from(length).min(7));
                Reply::In(head)
            }
            (SET_CONTROL_LINE_STATE, false, 0) => {
                self.lines = setup.value & 3;
                Reply::Ack(dwc3_device::usb_function::Effect::None)
            }
            _ => Reply::Stall,
        }
    }
}

impl Function for SerialPort {
    fn reset(&mut self) {
        self.standard.reset();
        self.lines = 0;
        self.expecting_coding = false;
    }

    fn set_speed(&mut self, speed: Speed) {
        self.standard.set_speed(speed);
    }

    fn setup(&mut self, setup: &Setup) -> Reply<'_> {
        self.expecting_coding = false;
        match setup.kind() {
            TYPE_STANDARD => {
                let strings = [MANUFACTURER_STRING, PRODUCT_STRING, self.serial];
                let reply = self.standard.answer(setup, &descriptors(&strings));
                if matches!(
                    reply,
                    Reply::Ack(dwc3_device::usb_function::Effect::Configure(0))
                ) {
                    self.lines = 0;
                }
                reply
            }
            TYPE_CLASS => self.class(*setup),
            _ => Reply::Stall,
        }
    }

    fn out_data(&mut self, data: &[u8]) -> Status {
        let expected = core::mem::take(&mut self.expecting_coding);
        match LineCoding::parse(data) {
            Some(coding) if expected => {
                self.line_coding = coding;
                Status::Ack
            }
            _ => Status::Stall,
        }
    }

    fn endpoints(&self) -> &[EndpointInfo] {
        self.standard.endpoints(&descriptors(&[]))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    /// The descriptors in a configuration, as (length, type) pairs.
    fn walk(bytes: &[u8]) -> std::vec::Vec<(u8, u8)> {
        let mut out = std::vec::Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            out.push((bytes[at], bytes[at + 1]));
            at += usize::from(bytes[at]);
        }
        assert_eq!(at, bytes.len(), "descriptor lengths overrun");
        out
    }

    #[test]
    fn configurations_add_up() {
        for config in [HIGH_SPEED_CONFIGURATION, FULL_SPEED_CONFIGURATION] {
            assert_eq!(
                usize::from(u16::from_le_bytes([config[2], config[3]])),
                config.len()
            );
            let endpoints = walk(&config).iter().filter(|d| d.1 == ENDPOINT).count();
            assert_eq!(endpoints, 3);
        }
    }

    #[test]
    fn identity() {
        assert_eq!(&DEVICE_DESCRIPTOR[8..12], &[0x09, 0x12, 0x10, 0x00]);
    }

    #[test]
    fn the_class_is_the_interfaces() {
        // Not a webcam's (0xEF, 2, 1): Android offers camera apps for it.
        assert_eq!(&DEVICE_DESCRIPTOR[4..7], &[0, 0, 0]);
        assert_eq!(&QUALIFIER[4..7], &[0, 0, 0]);
    }

    #[test]
    fn line_coding_round_trips() {
        let mut port = SerialPort::new("test");
        port.expecting_coding = true;
        let coding = [0x00, 0xC2, 0x01, 0x00, 0, 0, 8];
        assert_eq!(port.out_data(&coding), Status::Ack);
        assert_eq!(port.line_coding().rate, 115_200);
        assert_eq!(port.out_data(&coding), Status::Stall);
    }
}
