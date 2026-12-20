//! The call recorder's USB device: a USB Audio Class 2.0 headset
//! (usb-drivers' [`usb_audio`]), the hand-back interface, and the MTP
//! interface, as usb-drivers' DWC3 driver carries it. What a phone sees when
//! it is plugged into the call recorder.
//!
//! Interfaces: 0 to 2, the headset (audio control, the downlink, the
//! uplink); 3, [`hand_back`]'s, which lets the PC send the program back to
//! the loader; 4, MTP ([`mtp`]), through which a host browses the
//! recordings. Chapter 9 is usb-function's [`Standard`], but for
//! `SET_INTERFACE` and `GET_INTERFACE`, which the headset answers for its
//! interfaces and this device for the rest, and the BOS descriptor, which
//! [`hand_back`] does.

use dwc3_device::usb_function::{
    Effect, EndpointInfo, Function, Reply, Setup, Speed, Status,
    setup::{
        CONFIGURATION, DEVICE, DEVICE_QUALIFIER, GET_INTERFACE, RECIPIENT_INTERFACE, SET_INTERFACE,
        TYPE_STANDARD,
    },
    standard::{Descriptors, Standard, State},
};
pub use usb_audio::{
    FEEDBACK_IN, MICROPHONE_IN, NOMINAL_FEEDBACK, SAMPLE_BYTES, SAMPLE_RATE, SAMPLES_PER_PACKET,
    SPEAKER_OUT, feedback,
};

use super::{
    hand_back::{self, Answer},
    mtp::{self, Request},
    serial::{PRODUCT, VENDOR},
};

/// `bcdDevice`: not the console's 0x0100, under the same test IDs, so a
/// host that cached the console's descriptors by ID and release reads
/// these afresh; 2.01 since the hand-back interface, 2.02 since the
/// device class moved to the interfaces, 2.03 since the MTP interface.
const RELEASE: u16 = 0x0203;
/// String 1.
pub const MANUFACTURER_STRING: &str = "Zomp";
/// String 2.
pub const PRODUCT_STRING: &str = "Call Recorder";

/// The audio control interface, which clock requests go to.
pub const CONTROL_INTERFACE: u8 = 0;
/// The downlink: the host's audio to the device.
pub const SPEAKER_INTERFACE: u8 = CONTROL_INTERFACE + 1;
/// The uplink: the device's microphone to the host.
pub const MICROPHONE_INTERFACE: u8 = CONTROL_INTERFACE + 2;
/// The hand-back interface ([`hand_back`]).
pub const HAND_BACK_INTERFACE: u8 = CONTROL_INTERFACE + usb_audio::INTERFACES;
/// The MTP interface, through which a host browses the recordings.
pub const MTP_INTERFACE: u8 = HAND_BACK_INTERFACE + 1;
/// Every interface.
const INTERFACES: u8 = MTP_INTERFACE + 1;
/// The MTP interface's name: string 4, after the serial number.
const MTP_STRING: u8 = 4;

const CONTROL_PACKET: u8 = 64;
/// Bus powered: the phone powers the board.
const ATTRIBUTES_BUS_POWERED: u8 = 0x80;
/// 500 mA, in units of 2 mA.
const MAX_POWER: u8 = 250;

const fn low(value: u16) -> u8 {
    value.to_le_bytes()[0]
}

const fn high(value: u16) -> u8 {
    value.to_le_bytes()[1]
}

/// The device descriptor. The class is in the interfaces, not here: the
/// code for interface associations (0xEF, 2, 1) is also a webcam's, and
/// Android offered the phone's camera apps for the headset.
const DEVICE_DESCRIPTOR: [u8; 18] = [
    18,
    DEVICE,
    0x01,
    0x02, // bcdUSB 2.01: there is a BOS descriptor
    0x00,
    0x00,
    0x00, // the class is the interfaces'
    CONTROL_PACKET,
    low(VENDOR),
    high(VENDOR),
    low(PRODUCT),
    high(PRODUCT),
    low(RELEASE),
    high(RELEASE),
    1, // iManufacturer
    2, // iProduct
    3, // iSerialNumber
    1, // bNumConfigurations
];

/// The device qualifier.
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

/// The whole configuration's bytes.
const CONFIGURATION_BYTES: usize = 9 + usb_audio::DESCRIPTOR_BYTES + 9 + mtp::DESCRIPTOR_BYTES;

/// Append `part` to `bytes` at `at`: where the next part goes.
const fn put<const N: usize>(
    bytes: &mut [u8; CONFIGURATION_BYTES],
    at: usize,
    part: [u8; N],
) -> usize {
    let mut i = 0;
    while i < N {
        bytes[at + i] = part[i];
        i += 1;
    }
    at + N
}

const fn configuration(high_speed: bool) -> [u8; CONFIGURATION_BYTES] {
    let mut bytes = [0; CONFIGURATION_BYTES];
    #[allow(clippy::cast_possible_truncation, reason = "235 bytes")]
    let total = CONFIGURATION_BYTES as u16;
    let mut at = put(
        &mut bytes,
        0,
        [
            9,
            CONFIGURATION,
            low(total),
            high(total),
            INTERFACES,
            1, // bConfigurationValue
            0, // iConfiguration
            ATTRIBUTES_BUS_POWERED,
            MAX_POWER,
        ],
    );
    at = put(
        &mut bytes,
        at,
        usb_audio::descriptors(CONTROL_INTERFACE, high_speed),
    );
    at = put(&mut bytes, at, hand_back::interface(HAND_BACK_INTERFACE));
    let end = put(
        &mut bytes,
        at,
        mtp::descriptors(MTP_INTERFACE, MTP_STRING, high_speed),
    );
    assert!(
        end == CONFIGURATION_BYTES,
        "the parts fill the configuration"
    );
    bytes
}

const HIGH_SPEED_CONFIGURATION: [u8; CONFIGURATION_BYTES] = configuration(true);
const FULL_SPEED_CONFIGURATION: [u8; CONFIGURATION_BYTES] = configuration(false);

/// The Microsoft OS 2.0 descriptor set, for the hand-back interface and
/// the MTP interface, and the BOS descriptor that names it.
static MS_OS_SET: [u8; hand_back::SET_WITH_MTP_BYTES] =
    hand_back::descriptor_set_with_mtp(HAND_BACK_INTERFACE, MTP_INTERFACE);
static BOS: [u8; 40] = hand_back::bos(hand_back::SET_WITH_MTP_BYTES);

/// Every endpoint at a speed: MTP's, then the headset's downlink, its
/// feedback and the uplink. The first three, five or all are what the
/// device enables.
const fn all(high_speed: bool) -> [EndpointInfo; 6] {
    let [bulk_out, bulk_in, events] = mtp::endpoints(high_speed);
    let [speaker, feedback, microphone] = usb_audio::endpoints(high_speed);
    [bulk_out, bulk_in, events, speaker, feedback, microphone]
}

/// MTP's endpoints and the uplink's: the device's with only the uplink open.
const fn microphone_only(high_speed: bool) -> [EndpointInfo; 4] {
    let [bulk_out, bulk_in, events] = mtp::endpoints(high_speed);
    let [_, _, microphone] = usb_audio::endpoints(high_speed);
    [bulk_out, bulk_in, events, microphone]
}

static HIGH_SPEED_ENDPOINTS: [EndpointInfo; 6] = all(true);
static FULL_SPEED_ENDPOINTS: [EndpointInfo; 6] = all(false);
/// The headset's endpoints, which [`Standard`] answers endpoint requests
/// for (status, halt). MTP's are left out, as they always were: a host
/// cannot stall them under `Link`.
static HIGH_SPEED_AUDIO: [EndpointInfo; 3] = usb_audio::endpoints(true);
static FULL_SPEED_AUDIO: [EndpointInfo; 3] = usb_audio::endpoints(false);
static HIGH_SPEED_MICROPHONE_ONLY: [EndpointInfo; 4] = microphone_only(true);
static FULL_SPEED_MICROPHONE_ONLY: [EndpointInfo; 4] = microphone_only(false);

fn descriptors<'a>(strings: &'a [&'a str]) -> Descriptors<'a> {
    Descriptors {
        device: &DEVICE_DESCRIPTOR,
        qualifier: &QUALIFIER,
        full_speed: &FULL_SPEED_CONFIGURATION,
        high_speed: &HIGH_SPEED_CONFIGURATION,
        full_speed_endpoints: &FULL_SPEED_AUDIO,
        high_speed_endpoints: &HIGH_SPEED_AUDIO,
        strings,
    }
}

/// The device: chapter 9, the headset, the hand-back interface and MTP's
/// class requests.
#[derive(Clone, Debug)]
pub struct Headset {
    standard: Standard,
    audio: usb_audio::Headset,
    serial: &'static str,
    speed: Speed,
    /// Whether the bus has been reset or come up, or the device
    /// configured, since it was made: until then it lists no endpoints.
    started: bool,
    /// An MTP Cancel waits for its data stage.
    cancel_expected: bool,
    hand_back: bool,
    /// What the host last asked of MTP through a class request or a new
    /// configuration, not yet taken.
    mtp: Request,
}

impl Headset {
    /// The device, with `serial` as its serial number string.
    #[must_use]
    pub const fn new(serial: &'static str) -> Self {
        Self {
            standard: Standard::new(),
            audio: usb_audio::Headset::new(CONTROL_INTERFACE),
            serial,
            speed: Speed::High,
            started: false,
            cancel_expected: false,
            hand_back: false,
            mtp: Request::None,
        }
    }

    /// Whether the host has configured the device.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.standard.state() == State::Configured
    }

    /// Whether the host has the downlink open: it sends audio.
    #[must_use]
    pub const fn speaker_open(&self) -> bool {
        self.audio.speaker_open()
    }

    /// Whether the host has the uplink open: it wants the microphone.
    #[must_use]
    pub const fn microphone_open(&self) -> bool {
        self.audio.microphone_open()
    }

    /// Whether the PC asked for the loader ([`hand_back::HAND_BACK`]): the
    /// program should stop its device and go back to it.
    #[must_use]
    pub const fn hand_back_requested(&self) -> bool {
        self.hand_back
    }

    /// What the host asked of MTP since the last call: [`Request::Reset`]
    /// after a reset or a new configuration, [`Request::Cancel`], or
    /// nothing.
    pub fn take_mtp_request(&mut self) -> Request {
        core::mem::replace(&mut self.mtp, Request::None)
    }

    /// The speed the bus came up at, which decides the feedback's format.
    #[must_use]
    pub const fn speed(&self) -> Speed {
        self.speed
    }

    /// `SET_INTERFACE` and `GET_INTERFACE` on the hand-back and MTP
    /// interfaces, which have alternate setting 0 only.
    fn interface_request(&self, setup: Setup) -> Reply<'static> {
        if !self.is_configured() || setup.index >= u16::from(INTERFACES) {
            return Reply::Stall;
        }
        match (setup.request, setup.is_in(), setup.length) {
            (SET_INTERFACE, false, 0) if setup.value == 0 => {
                #[allow(clippy::cast_possible_truncation, reason = "below INTERFACES")]
                let interface = setup.index as u8;
                Reply::Ack(Effect::Interface {
                    interface,
                    alternate: 0,
                })
            }
            (GET_INTERFACE, true, 1) => Reply::In(&[0]),
            _ => Reply::Stall,
        }
    }
}

impl Function for Headset {
    fn reset(&mut self) {
        self.standard.reset();
        self.cancel_expected = false;
        self.mtp = Request::Reset;
        self.audio.close();
        self.started = true;
    }

    fn set_speed(&mut self, speed: Speed) {
        self.standard.set_speed(speed);
        self.speed = speed;
        self.started = true;
    }

    fn setup(&mut self, setup: &Setup) -> Reply<'_> {
        self.cancel_expected = false;
        if let Some(reply) = self.audio.setup(setup, self.is_configured()) {
            return reply;
        }
        if let Some(answer) = hand_back::answer_with(setup, HAND_BACK_INTERFACE, &BOS, &MS_OS_SET) {
            if answer == Answer::HandBack {
                self.hand_back = true;
            }
            return answer.reply(setup);
        }
        if let Some((reply, request)) = mtp::class(setup, MTP_INTERFACE) {
            if request == Request::Cancel {
                self.cancel_expected = true;
            } else if request == Request::Reset {
                self.mtp = Request::Reset;
            }
            return reply;
        }
        let interface_request = setup.recipient() == RECIPIENT_INTERFACE
            && matches!(setup.request, SET_INTERFACE | GET_INTERFACE);
        match setup.kind() {
            TYPE_STANDARD if interface_request => self.interface_request(*setup),
            TYPE_STANDARD => {
                let strings = [
                    MANUFACTURER_STRING,
                    PRODUCT_STRING,
                    self.serial,
                    mtp::INTERFACE_STRING,
                ];
                let reply = self.standard.answer(setup, &descriptors(&strings));
                if matches!(reply, Reply::Ack(Effect::Configure(_))) {
                    // A configuration, or none, starts with both streams
                    // closed and no MTP session.
                    self.audio.close();
                    self.started = true;
                    self.mtp = Request::Reset;
                }
                reply
            }
            _ => Reply::Stall,
        }
    }

    fn out_data(&mut self, data: &[u8]) -> Status {
        if let Some(status) = self.audio.out_data(data) {
            return status;
        }
        if core::mem::replace(&mut self.cancel_expected, false) && data.len() == 6 {
            self.mtp = Request::Cancel;
            return Status::Ack;
        }
        Status::Stall
    }

    fn endpoints(&self) -> &[EndpointInfo] {
        let high_speed = self.speed == Speed::High;
        let (all, microphone_only): (&[EndpointInfo], &[EndpointInfo]) = if high_speed {
            (&HIGH_SPEED_ENDPOINTS, &HIGH_SPEED_MICROPHONE_ONLY)
        } else {
            (&FULL_SPEED_ENDPOINTS, &FULL_SPEED_MICROPHONE_ONLY)
        };
        let listed = match (self.started, self.speaker_open(), self.microphone_open()) {
            (false, _, _) => 0,
            (true, false, true) => return microphone_only,
            (true, true, true) => 6,
            (true, true, false) => 5,
            (true, false, false) => 3,
        };
        all.get(..listed).unwrap_or(all)
    }
}

#[cfg(test)]
mod golden;

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec::Vec;

    use dwc3_device::usb_function::setup::{ENDPOINT, INTERFACE, TYPE_CLASS};

    use super::*;

    fn walk(bytes: &[u8]) -> Vec<(u8, u8, u8)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let subtype = bytes.get(at + 2).copied().unwrap_or(0);
            out.push((bytes[at], bytes[at + 1], subtype));
            at += usize::from(bytes[at]);
        }
        assert_eq!(at, bytes.len(), "descriptor lengths overrun");
        out
    }

    fn setup(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> Setup {
        Setup {
            request_type,
            request,
            value,
            index,
            length,
        }
    }

    fn configured() -> Headset {
        let mut headset = Headset::new("TEST");
        headset.reset();
        headset.set_speed(Speed::High);
        let _ = headset.setup(&setup(0x00, 5, 7, 0, 0));
        let reply = headset.setup(&setup(0x00, 9, 1, 0, 0));
        assert_eq!(reply, Reply::Ack(Effect::Configure(1)), "configured");
        headset
    }

    #[test]
    fn configurations_add_up() {
        for config in [HIGH_SPEED_CONFIGURATION, FULL_SPEED_CONFIGURATION] {
            assert_eq!(
                usize::from(u16::from_le_bytes([config[2], config[3]])),
                config.len(),
                "wTotalLength"
            );
            let parts = walk(&config);
            let interfaces = parts.iter().filter(|part| part.1 == INTERFACE).count();
            assert_eq!(interfaces, 7, "control, two of each stream, hand-back, MTP");
            let endpoints = parts.iter().filter(|part| part.1 == ENDPOINT).count();
            assert_eq!(endpoints, 6, "downlink, feedback, uplink, MTP's three");
        }
    }

    /// The streams' endpoints: those after MTP's, which are always there.
    fn streams(headset: &Headset) -> Vec<u8> {
        let all: Vec<u8> = headset.endpoints().iter().map(|e| e.address).collect();
        assert_eq!(all[..3], [mtp::BULK_OUT, mtp::BULK_IN, mtp::EVENTS_IN]);
        all[3..].to_vec()
    }

    #[test]
    fn alternate_settings_open_and_close_the_streams() {
        let mut headset = configured();
        assert!(streams(&headset).is_empty(), "both closed");
        let reply = headset.setup(&setup(0x01, SET_INTERFACE, 1, 1, 0));
        assert_eq!(
            reply,
            Reply::Ack(Effect::Interface {
                interface: 1,
                alternate: 1
            }),
            "the downlink opened"
        );
        assert_eq!(
            streams(&headset),
            [SPEAKER_OUT, FEEDBACK_IN],
            "with its feedback"
        );
        let _ = headset.setup(&setup(0x01, SET_INTERFACE, 1, 2, 0));
        assert_eq!(streams(&headset).len(), 3, "and the uplink");
        assert_eq!(
            headset.setup(&setup(0x81, GET_INTERFACE, 0, 2, 1)),
            Reply::In(&[1]),
            "GET_INTERFACE"
        );
        let _ = headset.setup(&setup(0x01, SET_INTERFACE, 0, 1, 0));
        assert_eq!(streams(&headset), [MICROPHONE_IN], "the uplink alone");
        assert_eq!(
            headset.setup(&setup(0x01, SET_INTERFACE, 1, 0, 0)),
            Reply::Stall,
            "the control interface has no alternate 1"
        );
        assert_eq!(
            headset.setup(&setup(0x01, SET_INTERFACE, 2, 1, 0)),
            Reply::Stall,
            "nor a stream an alternate 2"
        );
    }

    #[test]
    fn a_new_configuration_closes_the_streams() {
        let mut headset = configured();
        let _ = headset.setup(&setup(0x01, SET_INTERFACE, 1, 2, 0));
        let _ = headset.setup(&setup(0x00, 9, 1, 0, 0));
        assert!(streams(&headset).is_empty(), "closed");
        assert!(!headset.microphone_open(), "closed");
    }

    #[test]
    fn mtp_requests_reach_the_program() {
        let mut headset = configured();
        assert_eq!(headset.take_mtp_request(), Request::Reset, "configured");
        assert_eq!(headset.take_mtp_request(), Request::None);
        let class_out = TYPE_CLASS | RECIPIENT_INTERFACE;
        let index = u16::from(MTP_INTERFACE);
        assert_eq!(
            headset.setup(&setup(class_out, 0x64, 0, index, 6)),
            Reply::Out(6)
        );
        assert_eq!(headset.out_data(&[1, 0x40, 7, 0, 0, 0]), Status::Ack);
        assert_eq!(headset.take_mtp_request(), Request::Cancel);
        let _ = headset.setup(&setup(class_out, 0x66, 0, index, 0));
        assert_eq!(headset.take_mtp_request(), Request::Reset);
    }

    #[test]
    fn windows_is_told_of_mtp() {
        let mut headset = configured();
        let set = headset.setup(&setup(0xC0, hand_back::VENDOR_CODE, 0, 7, 512));
        let Reply::In(bytes) = set else {
            panic!("no set: {set:?}");
        };
        assert_eq!(bytes.len(), hand_back::SET_WITH_MTP_BYTES);
        assert!(bytes.windows(3).any(|w| w == b"MTP"));
    }

    #[test]
    fn clock_requests_reach_the_headset() {
        let mut headset = configured();
        // GET_CUR of the downlink's clock (entity 1) on interface 0.
        assert_eq!(
            headset.setup(&setup(0xA1, 1, 0x0100, 0x0100, 4)),
            Reply::In(&SAMPLE_RATE.to_le_bytes()),
            "GET_CUR"
        );
        assert_eq!(
            headset.setup(&setup(0x21, 1, 0x0100, 0x0100, 4)),
            Reply::Out(4),
            "SET_CUR"
        );
        assert_eq!(
            headset.out_data(&SAMPLE_RATE.to_le_bytes()),
            Status::Ack,
            "taken by the headset"
        );
        assert_eq!(
            headset.out_data(&[0; 6]),
            Status::Stall,
            "nothing more expected"
        );
    }

    #[test]
    fn endpoint_requests_reach_only_the_audio_endpoints() {
        let mut headset = configured();
        for endpoint in [mtp::BULK_OUT, mtp::BULK_IN, mtp::EVENTS_IN] {
            assert_eq!(
                headset.setup(&setup(0x82, 0, 0, u16::from(endpoint), 2)),
                Reply::Stall,
                "GET_STATUS of {endpoint:#x}"
            );
            assert_eq!(
                headset.setup(&setup(0x02, 3, 0, u16::from(endpoint), 0)),
                Reply::Stall,
                "SET_FEATURE(HALT) of {endpoint:#x}"
            );
        }
        assert_eq!(
            headset.setup(&setup(0x82, 0, 0, u16::from(SPEAKER_OUT), 2)),
            Reply::In(&[0, 0]),
            "the downlink's status"
        );
    }

    #[test]
    fn a_configuration_before_any_reset_lists_mtp() {
        let mut headset = Headset::new("TEST");
        let _ = headset.setup(&setup(0x00, 5, 7, 0, 0));
        let _ = headset.setup(&setup(0x00, 9, 1, 0, 0));
        assert_eq!(headset.endpoints().len(), 3, "MTP's");
    }

    #[test]
    fn feedback_is_48_samples_a_packet() {
        assert_eq!(
            feedback(Speed::High, NOMINAL_FEEDBACK),
            ([0, 0, 0x30, 0], 4),
            "16.16"
        );
        assert_eq!(
            feedback(Speed::Full, NOMINAL_FEEDBACK),
            ([0, 0, 0x0C, 0], 3),
            "10.14"
        );
    }
}
