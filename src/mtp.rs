//! The responder side of MTP (Media Transfer Protocol, built on PTP): what
//! lets a PC or a phone browse files on the board without the board giving
//! up its file system, as a USB drive would have to.
//!
//! The host sends a command container; the responder answers with a data
//! container when the operation has data for the host, then a response
//! container. [`Responder::command`] takes a command's bytes and returns
//! both, each to go out as its own bulk transfer. The transport (USB bulk
//! endpoints, in [`crate::usb::mtp`]) is not this module's business.
//!
//! What the board offers is one storage, read-only apart from deleting,
//! through [`Store`].

#[cfg(test)]
mod tests;

/// Container types.
const COMMAND: u16 = 1;
const DATA: u16 = 2;
const RESPONSE: u16 = 3;

/// The container header: length, type, code, transaction ID.
pub const HEADER: usize = 12;
/// The most parameters a command or response carries.
const MAX_PARAMS: usize = 5;
/// The largest response container.
pub const RESPONSE_BYTES: usize = HEADER + 4 * MAX_PARAMS;
/// The largest data container this answers with in one piece.
pub const DATA_BYTES: usize = 1024;

/// Operations.
pub mod op {
    /// Who the device is and what it supports; allowed outside a session.
    pub const GET_DEVICE_INFO: u16 = 0x1001;
    /// Opens a session, whose ID the host picks.
    pub const OPEN_SESSION: u16 = 0x1002;
    /// Closes it.
    pub const CLOSE_SESSION: u16 = 0x1003;
    /// The storages' IDs.
    pub const GET_STORAGE_IDS: u16 = 0x1004;
    /// A storage's kind, size and free space.
    pub const GET_STORAGE_INFO: u16 = 0x1005;
    /// How many objects a storage holds.
    pub const GET_NUM_OBJECTS: u16 = 0x1006;
    /// The objects' handles.
    pub const GET_OBJECT_HANDLES: u16 = 0x1007;
}

/// Response codes.
pub mod response {
    /// Done.
    pub const OK: u16 = 0x2001;
    /// Failed, for no reason PTP names.
    pub const GENERAL_ERROR: u16 = 0x2002;
    /// The operation needs a session.
    pub const SESSION_NOT_OPEN: u16 = 0x2003;
    /// Not one of the device info's operations.
    pub const OPERATION_NOT_SUPPORTED: u16 = 0x2005;
    /// A parameter this responder does not take, such as a format filter.
    pub const PARAMETER_NOT_SUPPORTED: u16 = 0x2006;
    /// No such storage.
    pub const INVALID_STORAGE_ID: u16 = 0x2008;
    /// A parameter out of range, such as session ID 0.
    pub const INVALID_PARAMETER: u16 = 0x201D;
    /// A session is open already; its ID is the parameter.
    pub const SESSION_ALREADY_OPEN: u16 = 0x201E;
}

/// The operations [`Responder`] answers, as the device info lists them.
const OPERATIONS: [u16; 7] = [
    op::GET_DEVICE_INFO,
    op::OPEN_SESSION,
    op::CLOSE_SESSION,
    op::GET_STORAGE_IDS,
    op::GET_STORAGE_INFO,
    op::GET_NUM_OBJECTS,
    op::GET_OBJECT_HANDLES,
];

/// The one storage's ID: physical storage 1, logical storage 1.
pub const STORAGE_ID: u32 = 0x0001_0001;
/// "All storages" and "all formats" in a command's parameters.
const ALL: u32 = 0xFFFF_FFFF;
/// Microsoft's vendor extension, which MTP is.
const MICROSOFT: u32 = 6;
/// Removable RAM: what an SD card is to PTP.
const REMOVABLE_RAM: u16 = 0x0004;
/// A file system with folders.
const HIERARCHICAL: u16 = 0x0002;
/// Read-only, but objects may be deleted.
const READ_ONLY_WITH_DELETE: u16 = 0x0002;

/// Who the device says it is.
#[derive(Clone, Copy, Debug)]
pub struct Identity<'a> {
    /// The manufacturer.
    pub manufacturer: &'a str,
    /// The product.
    pub model: &'a str,
    /// The firmware's version.
    pub version: &'a str,
    /// The serial number, which hosts use to recognise the device.
    pub serial: &'a str,
}

/// The storage the responder offers.
pub trait Store {
    /// Its size and free space, in bytes.
    fn space(&self) -> (u64, u64);
    /// How many objects it holds.
    fn count(&self) -> u32;
}

/// A command from the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    /// The operation.
    pub code: u16,
    /// Its transaction ID, which the answer repeats.
    pub transaction: u32,
    /// Its parameters; those not sent are 0.
    pub params: [u32; MAX_PARAMS],
}

impl Command {
    /// Parses a command container: `None` if it is not one.
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HEADER {
            return None;
        }
        let length = u32_at(bytes, 0) as usize;
        if u16_at(bytes, 4) != COMMAND || length != bytes.len() || length > RESPONSE_BYTES {
            return None;
        }
        let mut params = [0; MAX_PARAMS];
        for (i, p) in params.iter_mut().enumerate() {
            let at = HEADER + 4 * i;
            if at + 4 <= length {
                *p = u32_at(bytes, at);
            }
        }
        Some(Self {
            code: u16_at(bytes, 6),
            transaction: u32_at(bytes, 8),
            params,
        })
    }
}

/// What to send back for a command: a data container, if any, then the
/// response container, each its own transfer.
#[derive(Debug)]
pub struct Answer<'a> {
    /// The data container, when the operation has data for the host.
    pub data: Option<&'a [u8]>,
    /// The response container.
    pub response: &'a [u8],
}

/// The responder: the session, and buffers for its answers.
#[derive(Debug)]
pub struct Responder {
    session: Option<u32>,
    data: [u8; DATA_BYTES],
    response: [u8; RESPONSE_BYTES],
}

impl Default for Responder {
    fn default() -> Self {
        Self::new()
    }
}

impl Responder {
    /// No session yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            session: None,
            data: [0; DATA_BYTES],
            response: [0; RESPONSE_BYTES],
        }
    }

    /// Whether a session is open.
    #[must_use]
    pub const fn in_session(&self) -> bool {
        self.session.is_some()
    }

    /// Forgets the session, as a USB reset or a class reset does.
    pub fn reset(&mut self) {
        self.session = None;
    }

    /// Answers the command in `bytes`: `None` when it is not a command
    /// container, which the host should not send.
    pub fn command<S: Store>(
        &mut self,
        bytes: &[u8],
        identity: &Identity,
        store: &S,
    ) -> Option<Answer<'_>> {
        let command = Command::parse(bytes)?;
        let (code, data_len, params) = self.run(&command, identity, store);
        let mut writer = Writer::new(&mut self.response);
        writer.u32(0);
        writer.u16(RESPONSE);
        writer.u16(code);
        writer.u32(command.transaction);
        for p in params.iter().flatten() {
            writer.u32(*p);
        }
        let length = writer.at;
        put_u32(&mut self.response, 0, len32(length));
        let data = data_len.map(|n| {
            put_u32(&mut self.data, 0, len32(n));
            put_u16(&mut self.data, 4, DATA);
            put_u16(&mut self.data, 6, command.code);
            put_u32(&mut self.data, 8, command.transaction);
            &self.data[..n]
        });
        Some(Answer {
            data,
            response: &self.response[..length],
        })
    }

    /// Runs `command`: its response code, the data container's length if
    /// it has one (written to `self.data` past the header), and the
    /// response's parameters.
    fn run<S: Store>(
        &mut self,
        command: &Command,
        identity: &Identity,
        store: &S,
    ) -> (u16, Option<usize>, [Option<u32>; 1]) {
        let [p1, p2, p3, ..] = command.params;
        let none = [None];
        if command.code == op::GET_DEVICE_INFO {
            let n = device_info(&mut self.data, identity);
            return (response::OK, Some(n), none);
        }
        if command.code == op::OPEN_SESSION {
            return match self.session {
                Some(id) => (response::SESSION_ALREADY_OPEN, None, [Some(id)]),
                None if p1 == 0 => (response::INVALID_PARAMETER, None, none),
                None => {
                    self.session = Some(p1);
                    (response::OK, None, none)
                }
            };
        }
        if !OPERATIONS.contains(&command.code) {
            return (response::OPERATION_NOT_SUPPORTED, None, none);
        }
        if self.session.is_none() {
            return (response::SESSION_NOT_OPEN, None, none);
        }
        let storage_ok = p1 == STORAGE_ID || p1 == ALL;
        match command.code {
            op::CLOSE_SESSION => {
                self.session = None;
                (response::OK, None, none)
            }
            op::GET_STORAGE_IDS => {
                let mut w = Writer::new(&mut self.data[HEADER..]);
                w.u32(1);
                w.u32(STORAGE_ID);
                (response::OK, Some(HEADER + w.at), none)
            }
            op::GET_STORAGE_INFO if p1 == STORAGE_ID => {
                let (size, free) = store.space();
                let mut w = Writer::new(&mut self.data[HEADER..]);
                w.u16(REMOVABLE_RAM);
                w.u16(HIERARCHICAL);
                w.u16(READ_ONLY_WITH_DELETE);
                w.u64(size);
                w.u64(free);
                w.u32(ALL); // free space in objects: not counted
                w.string("SD card");
                w.string("");
                (response::OK, Some(HEADER + w.at), none)
            }
            op::GET_STORAGE_INFO => (response::INVALID_STORAGE_ID, None, none),
            // Formats and folders are not told apart yet: everything is in
            // the root.
            op::GET_NUM_OBJECTS | op::GET_OBJECT_HANDLES if !storage_ok => {
                (response::INVALID_STORAGE_ID, None, none)
            }
            op::GET_NUM_OBJECTS | op::GET_OBJECT_HANDLES if p2 != 0 && p2 != ALL => {
                (response::PARAMETER_NOT_SUPPORTED, None, none)
            }
            op::GET_NUM_OBJECTS | op::GET_OBJECT_HANDLES if p3 != 0 && p3 != ALL => {
                (response::PARAMETER_NOT_SUPPORTED, None, none)
            }
            op::GET_NUM_OBJECTS => (response::OK, None, [Some(store.count())]),
            op::GET_OBJECT_HANDLES => {
                let mut w = Writer::new(&mut self.data[HEADER..]);
                // No objects yet.
                w.u32(0);
                (response::OK, Some(HEADER + w.at), none)
            }
            _ => (response::GENERAL_ERROR, None, none),
        }
    }
}

/// The device info dataset after the header: its container's length.
fn device_info(data: &mut [u8; DATA_BYTES], identity: &Identity) -> usize {
    let mut w = Writer::new(&mut data[HEADER..]);
    w.u16(100); // PTP 1.00
    w.u32(MICROSOFT);
    w.u16(100);
    w.string("microsoft.com: 1.0; ");
    w.u16(0); // functional mode: standard
    w.u32(len32(OPERATIONS.len()));
    for code in OPERATIONS {
        w.u16(code);
    }
    w.u32(0); // events
    w.u32(0); // device properties
    w.u32(0); // capture formats
    w.u32(0); // playback formats
    w.string(identity.manufacturer);
    w.string(identity.model);
    w.string(identity.version);
    w.string(identity.serial);
    HEADER + w.at
}

/// Writes little-endian values and PTP strings to a buffer, dropping what
/// does not fit.
struct Writer<'a> {
    bytes: &'a mut [u8],
    at: usize,
}

impl<'a> Writer<'a> {
    fn new(bytes: &'a mut [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn put(&mut self, part: &[u8]) {
        if let Some(place) = self.bytes.get_mut(self.at..self.at + part.len()) {
            place.copy_from_slice(part);
        }
        self.at += part.len();
    }

    fn u16(&mut self, value: u16) {
        self.put(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.put(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.put(&value.to_le_bytes());
    }

    /// A PTP string: its length in UTF-16 units with the terminator, then
    /// the units; an empty string is one zero byte. ASCII only, at most
    /// 254 characters.
    fn string(&mut self, text: &str) {
        let text = &text.as_bytes()[..text.len().min(254)];
        if text.is_empty() {
            self.put(&[0]);
            return;
        }
        #[expect(clippy::cast_possible_truncation, reason = "at most 255")]
        self.put(&[(text.len() + 1) as u8]);
        for &c in text {
            self.u16(u16::from(c));
        }
        self.u16(0);
    }
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn put_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// A container's length, which fits: containers here are small.
#[expect(clippy::cast_possible_truncation, reason = "below DATA_BYTES")]
const fn len32(bytes: usize) -> u32 {
    bytes as u32
}
