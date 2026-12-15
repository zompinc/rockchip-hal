//! The board side's resident loader (`src/loader.rs` in the library,
//! `firmware/src/bin/dram-loader.rs`): finding its USB serial port, and its
//! protocol. Each command is a 24-byte header (magic `RKL1`, command,
//! address, payload length, payload CRC-32), then for a write the payload;
//! each gets a 16-byte reply (magic, status, value), which a long STORE
//! precedes with BUSY replies. `docs/loader-protocol.md` has the bytes.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use crate::Result;

/// The loader's USB serial port: pid.codes' vendor ID and a test product ID.
pub const VID: u16 = 0x1209;
pub const PID: u16 = 0x0010;
/// How its USB serial number ends (`rockchip-hal-loader`), which tells it
/// from a program's serial port with the same IDs.
const SERIAL_SUFFIX: &str = "-loader";

const MAGIC: [u8; 4] = *b"RKL1";
/// The newest version this speaks; it also speaks version 1, which has no
/// STORE or BOOT, and 2, which has no BUSY and no board in HELLO's reply.
const VERSION: u32 = 3;
/// The one board this knows how to stage and lay out slot images for: the
/// Radxa ZERO 3W. A loader before version 3 is always this board.
const BOARD: [u8; 4] = *b"RZ3W";
const HELLO: u32 = 1;
const WRITE: u32 = 2;
const RUN: u32 = 3;
const STORE: u32 = 4;
const BOOT: u32 = 5;
/// The status that says a command is still running; its reply follows.
const BUSY: u32 = 6;
/// How long the loader may take to answer, or to send BUSY again; a write's
/// reply comes after the whole payload.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether a serial port is the loader's.
pub fn is_loader(port: &serialport::SerialPortInfo) -> bool {
    matches!(&port.port_type, serialport::SerialPortType::UsbPort(u)
        if u.vid == VID && u.pid == PID
            && u.serial_number.as_deref().is_some_and(|s| s.to_ascii_lowercase().ends_with(SERIAL_SUFFIX)))
}

/// Whether a serial port has the board's USB IDs: the loader's, or a
/// program's serial port. Never the console.
pub fn is_board(port: &serialport::SerialPortInfo) -> bool {
    matches!(&port.port_type, serialport::SerialPortType::UsbPort(u)
        if u.vid == VID && u.pid == PID)
}

/// The loader's port, if it is on USB.
pub fn find() -> Option<String> {
    serialport::available_ports()
        .ok()?
        .into_iter()
        .find(is_loader)
        .map(|p| p.port_name)
}

/// Waits up to `limit` for the loader's port.
pub fn wait(limit: Duration) -> Option<String> {
    let start = Instant::now();
    while start.elapsed() < limit {
        if let Some(p) = find() {
            return Some(p);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    None
}

/// CRC-32, as the loader computes it (IEEE, as gzip's).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(data);
    crc.sum()
}

fn header(command: u32, address: u64, payload: &[u8]) -> Result<[u8; 24]> {
    let mut b = [0; 24];
    b[0..4].copy_from_slice(&MAGIC);
    b[4..8].copy_from_slice(&command.to_le_bytes());
    b[8..16].copy_from_slice(&address.to_le_bytes());
    let len = u32::try_from(payload.len()).map_err(|_| "payload over 4 GiB")?;
    b[16..20].copy_from_slice(&len.to_le_bytes());
    b[20..24].copy_from_slice(&crc32(payload).to_le_bytes());
    Ok(b)
}

/// A reply's status and value.
fn parse_reply(b: &[u8; 16]) -> Result<(u32, u32)> {
    if b[0..4] != MAGIC {
        return Err(format!("the loader answered {b:02x?}, not a reply"));
    }
    let word = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    Ok((word(4), word(8)))
}

fn status_text(status: u32) -> &'static str {
    match status {
        1 => "bad magic",
        2 => "unknown command",
        3 => "outside the memory programs may use",
        4 => "CRC mismatch",
        5 => "the store failed; the board's console says why",
        _ => "unknown status",
    }
}

/// The loader, through its serial port.
pub struct Loader {
    port: Box<dyn serialport::SerialPort>,
    name: String,
    version: u32,
}

/// Reads replies from `port` until one is not BUSY, calling `busy` with
/// each BUSY's value; gives up when nothing comes for `timeout`.
fn await_reply<R: Read + ?Sized>(
    port: &mut R,
    timeout: Duration,
    mut busy: impl FnMut(u32),
) -> std::io::Result<Option<[u8; 16]>> {
    let mut reply = [0u8; 16];
    let mut got = 0;
    let mut start = Instant::now();
    loop {
        match port.read(&mut reply[got..]) {
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return Err(e),
        }
        if got == reply.len() {
            if reply[0..4] == MAGIC && reply[4..8] == BUSY.to_le_bytes() {
                busy(u32::from_le_bytes([
                    reply[8], reply[9], reply[10], reply[11],
                ]));
                got = 0;
                start = Instant::now();
                continue;
            }
            return Ok(Some(reply));
        }
        if start.elapsed() > timeout {
            return Ok(None);
        }
    }
}

impl Loader {
    /// Opens the loader's port and checks it answers.
    pub fn open(name: &str) -> Result<Self> {
        let port = serialport::new(name, 115_200)
            .timeout(Duration::from_millis(100))
            .open()
            .map_err(|e| format!("the loader's port {name}: {e}"))?;
        let mut loader = Loader {
            port,
            name: name.to_owned(),
            version: 0,
        };
        let reply = loader.exchange(header(HELLO, 0, &[])?, HELLO, 0, &[], |_| {})?;
        let version = parse_reply(&reply)?.1;
        if !(1..=VERSION).contains(&version) {
            return Err(format!(
                "the loader speaks version {version}, rockchip-run up to {VERSION}"
            ));
        }
        let board = if version >= 3 {
            [reply[12], reply[13], reply[14], reply[15]]
        } else {
            BOARD
        };
        if board != BOARD {
            return Err(format!(
                "the loader is on board {}; rockchip-run knows only {} (the Radxa ZERO 3W)",
                String::from_utf8_lossy(&board),
                String::from_utf8_lossy(&BOARD)
            ));
        }
        loader.version = version;
        Ok(loader)
    }

    fn command(&mut self, command: u32, address: u64, payload: &[u8]) -> Result<u32> {
        self.command_header(
            header(command, address, payload)?,
            command,
            address,
            payload,
            |_| {},
        )
    }

    /// Sends a command and returns its reply, whatever its status.
    fn exchange(
        &mut self,
        header: [u8; 24],
        command: u32,
        address: u64,
        payload: &[u8],
        busy: impl FnMut(u32),
    ) -> Result<[u8; 16]> {
        let io = |e: std::io::Error| format!("the loader's port {}: {e}", self.name);
        self.port.write_all(&header).map_err(io)?;
        for chunk in payload.chunks(64 * 1024) {
            self.port.write_all(chunk).map_err(io)?;
        }
        self.port.flush().map_err(io)?;
        await_reply(&mut *self.port, REPLY_TIMEOUT, busy)
            .map_err(io)?
            .ok_or_else(|| {
                format!(
                    "the loader did not answer command {command} at {address:#x} within {} s",
                    REPLY_TIMEOUT.as_secs()
                )
            })
    }

    fn command_header(
        &mut self,
        header: [u8; 24],
        command: u32,
        address: u64,
        payload: &[u8],
        busy: impl FnMut(u32),
    ) -> Result<u32> {
        let reply = self.exchange(header, command, address, payload, busy)?;
        match parse_reply(&reply)? {
            (0, value) => Ok(value),
            (status, value) => Err(format!(
                "the loader refused command {command} at {address:#x}: {} ({value:#x})",
                status_text(status)
            )),
        }
    }

    /// Writes `data` at `address`, checked by CRC-32.
    pub fn write(&mut self, address: u64, data: &[u8]) -> Result<()> {
        self.command(WRITE, address, data).map(|_| ())
    }

    /// Runs the program at `address`. The loader then leaves USB.
    pub fn run(mut self, address: u64) -> Result<()> {
        self.command(RUN, address, &[]).map(|_| ())
    }

    fn needs_v2(&self, what: &str) -> Result<()> {
        if self.version < 2 {
            return Err(format!(
                "{what} needs loader version 2; the board's is version {}: update the card's \
                 loader with --sd-boot",
                self.version
            ));
        }
        Ok(())
    }

    /// Stores the slot image of `length` bytes already written at `address`
    /// to the SD card's spare slot, to boot next on trial. Returns the
    /// slot's index.
    pub fn store(&mut self, address: u64, length: u32) -> Result<u32> {
        self.needs_v2("storing a slot")?;
        let mut h = header(STORE, address, &[])?;
        h[16..20].copy_from_slice(&length.to_le_bytes());
        self.command_header(h, STORE, address, &[], |done| {
            eprintln!(
                "rockchip-run: storing the slot: {} of {} KiB written",
                done / 1024,
                length / 1024
            );
        })
    }

    /// Boots the slot the card's boot log names. The loader then leaves USB.
    pub fn boot(mut self) -> Result<()> {
        self.needs_v2("booting a slot")?;
        self.command(BOOT, 0, &[]).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_matches_the_loader_s() {
        // The same header as the library's `loader::tests`.
        let h = header(WRITE, 0xfdcc_1000, b"123456789").unwrap();
        assert_eq!(&h[0..4], b"RKL1");
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), WRITE);
        assert_eq!(
            u64::from_le_bytes(h[8..16].try_into().unwrap()),
            0xfdcc_1000
        );
        assert_eq!(u32::from_le_bytes(h[16..20].try_into().unwrap()), 9);
        assert_eq!(
            u32::from_le_bytes(h[20..24].try_into().unwrap()),
            0xCBF4_3926
        );
    }

    #[test]
    fn replies() {
        let mut r = [0u8; 16];
        r[0..4].copy_from_slice(b"RKL1");
        r[8] = 1;
        assert_eq!(parse_reply(&r), Ok((0, 1)));
        r[0] = 0;
        assert!(parse_reply(&r).is_err());
    }

    fn reply(status: u32, value: u32) -> [u8; 16] {
        let mut r = [0u8; 16];
        r[0..4].copy_from_slice(b"RKL1");
        r[4..8].copy_from_slice(&status.to_le_bytes());
        r[8..12].copy_from_slice(&value.to_le_bytes());
        r
    }

    #[test]
    fn busy_replies_keep_it_waiting() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&reply(BUSY, 65_536));
        stream.extend_from_slice(&reply(BUSY, 131_072));
        stream.extend_from_slice(&reply(0, 1));
        let mut seen = Vec::new();
        let got = await_reply(
            &mut std::io::Cursor::new(stream),
            Duration::from_millis(50),
            |v| seen.push(v),
        )
        .unwrap();
        assert_eq!(got, Some(reply(0, 1)));
        assert_eq!(seen, [65_536, 131_072]);
    }

    #[test]
    fn silence_times_out() {
        let got = await_reply(
            &mut std::io::Cursor::new(Vec::new()),
            Duration::from_millis(20),
            |_| {},
        )
        .unwrap();
        assert_eq!(got, None);
    }
}
