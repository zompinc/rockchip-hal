//! What the host reads of the headset, byte for byte, against a recording
//! (`golden.hex`): every descriptor at both speeds, the Microsoft OS 2.0
//! set, and the endpoints with both streams open. A change to the device's
//! make-up shows here first. `GOLDEN_WRITE=1` records it anew.

extern crate std;

use std::{format, string::String, vec::Vec};

use super::*;

fn setup(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> Setup {
    Setup {
        request_type,
        request,
        value,
        index,
        length,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Each request's name and what the headset answered, at `speed`.
fn answers(speed: Speed) -> Vec<(String, String)> {
    let mut headset = Headset::new("TEST");
    headset.reset();
    headset.set_speed(speed);
    let _ = headset.setup(&setup(0x00, 5, 7, 0, 0));
    let _ = headset.setup(&setup(0x00, 9, 1, 0, 0));
    let mut requests = Vec::new();
    for (name, value, index) in [
        ("device", 0x0100, 0),
        ("configuration", 0x0200, 0),
        ("qualifier", 0x0600, 0),
        ("other speed", 0x0700, 0),
        ("languages", 0x0300, 0),
        ("string 1", 0x0301, 0x0409),
        ("string 2", 0x0302, 0x0409),
        ("string 3", 0x0303, 0x0409),
        ("string 4", 0x0304, 0x0409),
        ("bos", 0x0F00, 0),
    ] {
        requests.push((name, setup(0x80, 6, value, index, 1024)));
    }
    requests.push(("ms os set", setup(0xC0, hand_back::VENDOR_CODE, 0, 7, 1024)));
    let mut out = Vec::new();
    for (name, request) in requests {
        let answer = match headset.setup(&request) {
            Reply::In(bytes) => hex(bytes),
            other => format!("{other:?}"),
        };
        out.push((format!("{speed:?} {name}"), answer));
    }
    for interface in [SPEAKER_INTERFACE, MICROPHONE_INTERFACE] {
        let _ = headset.setup(&setup(0x01, SET_INTERFACE, 1, u16::from(interface), 0));
    }
    let endpoints: Vec<String> = headset
        .endpoints()
        .iter()
        .map(|e| {
            format!(
                "{:02x}/{:?}/{}/{}",
                e.address, e.kind, e.max_packet, e.interval
            )
        })
        .collect();
    out.push((format!("{speed:?} endpoints"), endpoints.join(",")));
    out
}

#[test]
fn the_host_reads_what_it_always_has() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/usb/audio/golden.hex");
    let now: String = [Speed::High, Speed::Full]
        .into_iter()
        .flat_map(answers)
        .map(|(name, answer)| format!("{name}: {answer}\n"))
        .collect();
    if std::env::var_os("GOLDEN_WRITE").is_some() {
        std::fs::write(path, &now).expect("write golden.hex");
    }
    let recorded = std::fs::read_to_string(path).expect("golden.hex");
    for (now, recorded) in now.lines().zip(recorded.lines()) {
        assert_eq!(now, recorded, "as recorded");
    }
    assert_eq!(now.lines().count(), recorded.lines().count(), "as many");
}
