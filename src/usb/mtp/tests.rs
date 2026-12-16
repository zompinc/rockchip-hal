extern crate std;

use std::{collections::VecDeque, vec::Vec};

use dwc3_device::usb_function::setup::{DIRECTION_IN, RECIPIENT_DEVICE};

use super::*;
use crate::mtp::{op, response};

struct Card;

impl Store for Card {
    fn space(&self) -> (u64, u64) {
        (1 << 30, 1 << 29)
    }

    fn count(&self) -> u32 {
        0
    }
}

const IDENTITY: Identity = Identity {
    manufacturer: "Zomp",
    model: "Call Recorder",
    version: "1.0",
    serial: "1",
};

/// The endpoints: packets the host sent, and transfers that went out, each
/// leaving when the next poll finds it queued.
#[derive(Default)]
struct Host {
    out: VecDeque<Vec<u8>>,
    queued: Option<Vec<u8>>,
    sent: Vec<Vec<u8>>,
}

impl Bulk for Host {
    fn read(&mut self, address: u8, bytes: &mut [u8]) -> usize {
        assert_eq!(address, BULK_OUT);
        let Some(packet) = self.out.pop_front() else {
            return 0;
        };
        bytes[..packet.len()].copy_from_slice(&packet);
        packet.len()
    }

    fn write(&mut self, address: u8, bytes: &[u8]) -> usize {
        assert_eq!(address, BULK_IN);
        assert!(self.queued.is_none(), "one transfer at a time");
        self.queued = Some(bytes.to_vec());
        bytes.len()
    }

    fn pending(&self, _: u8) -> usize {
        self.queued.as_ref().map_or(0, Vec::len)
    }
}

impl Host {
    /// The controller sends what is queued.
    fn send(&mut self) {
        if let Some(t) = self.queued.take() {
            self.sent.push(t);
        }
    }
}

fn command(code: u16, transaction: u32, params: &[u32]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&((12 + 4 * params.len()) as u32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&code.to_le_bytes());
    b.extend_from_slice(&transaction.to_le_bytes());
    for p in params {
        b.extend_from_slice(&p.to_le_bytes());
    }
    b
}

fn run(link: &mut Link, host: &mut Host) {
    for _ in 0..10 {
        link.poll(host, &IDENTITY, &Card);
        host.send();
    }
}

fn kind_and_code(t: &[u8]) -> (u16, u16) {
    (
        u16::from_le_bytes([t[4], t[5]]),
        u16::from_le_bytes([t[6], t[7]]),
    )
}

#[test]
fn data_then_response_each_its_own_transfer() {
    let (mut link, mut host) = (Link::new(), Host::default());
    host.out.push_back(command(op::GET_DEVICE_INFO, 0, &[]));
    run(&mut link, &mut host);
    assert_eq!(host.sent.len(), 2);
    assert_eq!(kind_and_code(&host.sent[0]), (2, op::GET_DEVICE_INFO));
    assert_eq!(kind_and_code(&host.sent[1]), (3, response::OK));
}

#[test]
fn a_command_in_two_packets_is_put_together() {
    let (mut link, mut host) = (Link::new(), Host::default());
    let c = command(op::OPEN_SESSION, 0, &[1]);
    host.out.push_back(c[..6].to_vec());
    host.out.push_back(c[6..].to_vec());
    run(&mut link, &mut host);
    assert_eq!(host.sent.len(), 1);
    assert_eq!(kind_and_code(&host.sent[0]), (3, response::OK));
    assert!(link.in_session());
}

#[test]
fn a_reset_closes_the_session() {
    let (mut link, mut host) = (Link::new(), Host::default());
    host.out.push_back(command(op::OPEN_SESSION, 0, &[1]));
    run(&mut link, &mut host);
    link.reset(Request::Cancel);
    assert!(link.in_session());
    link.reset(Request::Reset);
    assert!(!link.in_session());
}

fn setup(request_type: u8, request: u8, index: u16, length: u16) -> Setup {
    Setup {
        request_type,
        request,
        value: 0,
        index,
        length,
    }
}

#[test]
fn class_requests() {
    let to_interface = TYPE_CLASS | RECIPIENT_INTERFACE;
    let (reply, request) = class(&setup(DIRECTION_IN | to_interface, 0x67, 4, 4), 4).unwrap();
    assert_eq!(request, Request::None);
    assert!(matches!(reply, Reply::In(&[4, 0, 0x01, 0x20])));
    let (reply, request) = class(&setup(to_interface, 0x64, 4, 6), 4).unwrap();
    assert_eq!(
        (request, matches!(reply, Reply::Out(6))),
        (Request::Cancel, true)
    );
    let (_, request) = class(&setup(to_interface, 0x66, 4, 0), 4).unwrap();
    assert_eq!(request, Request::Reset);
    assert!(
        class(&setup(to_interface, 0x66, 3, 0), 4).is_none(),
        "another interface"
    );
    assert!(class(&setup(TYPE_CLASS | RECIPIENT_DEVICE, 0x66, 4, 0), 4).is_none());
}

#[test]
fn descriptors_match_the_endpoints() {
    for high in [true, false] {
        let d = descriptors(4, 4, high);
        assert_eq!(&d[..9], &[9, INTERFACE, 4, 0, 3, 0xFF, 0xFF, 0, 4]);
        for (i, e) in endpoints(high).iter().enumerate() {
            let at = 9 + 7 * i;
            assert_eq!(d[at + 2], e.address);
            assert_eq!(u16::from_le_bytes([d[at + 4], d[at + 5]]), e.max_packet);
            assert_eq!(d[at + 6], e.interval);
        }
    }
}
