extern crate std;

use std::{string::String, vec, vec::Vec};

use super::*;

struct Card;

impl Store for Card {
    fn space(&self) -> (u64, u64) {
        (64 << 30, 60 << 30)
    }

    fn count(&self) -> u32 {
        0
    }
}

const IDENTITY: Identity = Identity {
    manufacturer: "Zomp",
    model: "Call Recorder",
    version: "1.0",
    serial: "1234",
};

fn command(code: u16, transaction: u32, params: &[u32]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&((HEADER + 4 * params.len()) as u32).to_le_bytes());
    b.extend_from_slice(&COMMAND.to_le_bytes());
    b.extend_from_slice(&code.to_le_bytes());
    b.extend_from_slice(&transaction.to_le_bytes());
    for p in params {
        b.extend_from_slice(&p.to_le_bytes());
    }
    b
}

/// The answer's data (after its header, checked) and response code and
/// parameters.
fn ask(
    r: &mut Responder,
    code: u16,
    transaction: u32,
    params: &[u32],
) -> (Option<Vec<u8>>, u16, Vec<u32>) {
    let answer = r
        .command(&command(code, transaction, params), &IDENTITY, &Card)
        .unwrap();
    let data = answer.data.map(|d| {
        assert_eq!(u32_at(d, 0) as usize, d.len());
        assert_eq!(u16_at(d, 4), DATA);
        assert_eq!(u16_at(d, 6), code);
        assert_eq!(u32_at(d, 8), transaction);
        d[HEADER..].to_vec()
    });
    let resp = answer.response;
    assert_eq!(u32_at(resp, 0) as usize, resp.len());
    assert_eq!(u16_at(resp, 4), RESPONSE);
    assert_eq!(u32_at(resp, 8), transaction);
    let params = resp[HEADER..].chunks(4).map(|c| u32_at(c, 0)).collect();
    (data, u16_at(resp, 6), params)
}

/// Reads a PTP string at `at`: the text and where the next field is.
fn string(b: &[u8], at: usize) -> (String, usize) {
    let n = usize::from(b[at]);
    let text = (0..n.saturating_sub(1))
        .map(|i| char::from(b[at + 1 + 2 * i]))
        .collect();
    (text, at + 1 + 2 * n)
}

#[test]
fn device_info_lists_the_operations_and_identity() {
    let mut r = Responder::new();
    let (data, code, _) = ask(&mut r, op::GET_DEVICE_INFO, 0, &[]);
    assert_eq!(code, response::OK);
    let d = data.unwrap();
    assert_eq!(u16_at(&d, 0), 100);
    assert_eq!(u32_at(&d, 2), MICROSOFT);
    let (ext, mut at) = string(&d, 8);
    assert_eq!(ext, "microsoft.com: 1.0; ");
    at += 2; // functional mode
    let ops = u32_at(&d, at) as usize;
    let listed: Vec<u16> = (0..ops).map(|i| u16_at(&d, at + 4 + 2 * i)).collect();
    assert_eq!(listed, OPERATIONS);
    at += 4 + 2 * ops;
    for _ in 0..4 {
        assert_eq!(u32_at(&d, at), 0);
        at += 4;
    }
    let mut strings = Vec::new();
    for _ in 0..4 {
        let (s, next) = string(&d, at);
        strings.push(s);
        at = next;
    }
    assert_eq!(strings, ["Zomp", "Call Recorder", "1.0", "1234"]);
    assert_eq!(at, d.len());
}

#[test]
fn a_session_must_be_open() {
    let mut r = Responder::new();
    let (_, code, _) = ask(&mut r, op::GET_STORAGE_IDS, 1, &[]);
    assert_eq!(code, response::SESSION_NOT_OPEN);
    assert_eq!(
        ask(&mut r, op::OPEN_SESSION, 0, &[0]).1,
        response::INVALID_PARAMETER
    );
    assert_eq!(ask(&mut r, op::OPEN_SESSION, 0, &[7]).1, response::OK);
    assert!(r.in_session());
    let (_, code, params) = ask(&mut r, op::OPEN_SESSION, 0, &[8]);
    assert_eq!((code, params), (response::SESSION_ALREADY_OPEN, vec![7]));
    assert_eq!(ask(&mut r, op::CLOSE_SESSION, 2, &[]).1, response::OK);
    assert!(!r.in_session());
}

#[test]
fn one_storage_with_its_space() {
    let mut r = Responder::new();
    ask(&mut r, op::OPEN_SESSION, 0, &[1]);
    let (data, code, _) = ask(&mut r, op::GET_STORAGE_IDS, 1, &[]);
    assert_eq!(code, response::OK);
    let d = data.unwrap();
    assert_eq!((u32_at(&d, 0), u32_at(&d, 4)), (1, STORAGE_ID));

    let (data, code, _) = ask(&mut r, op::GET_STORAGE_INFO, 2, &[STORAGE_ID]);
    assert_eq!(code, response::OK);
    let d = data.unwrap();
    assert_eq!(u16_at(&d, 0), REMOVABLE_RAM);
    assert_eq!(u16_at(&d, 4), READ_ONLY_WITH_DELETE);
    assert_eq!(u64::from_le_bytes(d[6..14].try_into().unwrap()), 64 << 30);
    assert_eq!(u64::from_le_bytes(d[14..22].try_into().unwrap()), 60 << 30);
    let (description, at) = string(&d, 26);
    assert_eq!(description, "SD card");
    assert_eq!(string(&d, at), (String::new(), d.len()));

    let (_, code, _) = ask(&mut r, op::GET_STORAGE_INFO, 3, &[2]);
    assert_eq!(code, response::INVALID_STORAGE_ID);
}

#[test]
fn an_empty_storage_lists_nothing() {
    let mut r = Responder::new();
    ask(&mut r, op::OPEN_SESSION, 0, &[1]);
    let (_, code, params) = ask(&mut r, op::GET_NUM_OBJECTS, 1, &[ALL, 0, 0]);
    assert_eq!((code, params), (response::OK, vec![0]));
    let (data, code, _) = ask(&mut r, op::GET_OBJECT_HANDLES, 2, &[STORAGE_ID, 0, ALL]);
    assert_eq!(code, response::OK);
    assert_eq!(data.unwrap(), 0u32.to_le_bytes());
}

#[test]
fn other_operations_are_not_supported() {
    let mut r = Responder::new();
    ask(&mut r, op::OPEN_SESSION, 0, &[1]);
    // GetObjectPropsSupported, which Windows asks.
    let (data, code, _) = ask(&mut r, 0x9801, 1, &[0x3000]);
    assert_eq!((data, code), (None, response::OPERATION_NOT_SUPPORTED));
}

#[test]
fn what_is_not_a_command_is_ignored() {
    let mut r = Responder::new();
    let mut data = command(op::GET_DEVICE_INFO, 0, &[]);
    data[4] = DATA as u8;
    assert!(r.command(&data, &IDENTITY, &Card).is_none());
    assert!(r.command(&[1, 2, 3], &IDENTITY, &Card).is_none());
}
