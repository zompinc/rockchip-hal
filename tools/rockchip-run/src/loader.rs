//! The board side's resident loader (`src/loader.rs` in the library,
//! `firmware/src/bin/dram-loader.rs`): finding its USB serial port, and
//! talking to it through ab-boot's `ab-boot-loader`, whose `PROTOCOL.md`
//! has the bytes.

use std::time::{Duration, Instant};

use ab_boot_loader::host::Client;

use crate::Result;

pub use ab_boot_loader::{PID, VID};

/// The one board this knows how to stage and lay out slot images for: the
/// Radxa ZERO 3W. A loader before version 3 does not say, and is always
/// this board.
const BOARD: [u8; 4] = *b"RZ3W";

/// Whether a serial port is a loader's.
pub fn is_loader(port: &serialport::SerialPortInfo) -> bool {
    matches!(&port.port_type, serialport::SerialPortType::UsbPort(u)
        if u.vid == VID && u.pid == PID
            && u.serial_number.as_deref().is_some_and(ab_boot_loader::is_loader_serial))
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

/// The loader, through its serial port.
pub struct Loader {
    client: Client<Box<dyn serialport::SerialPort>>,
    name: String,
}

impl Loader {
    /// Opens the loader's port and checks it answers, for this board.
    pub fn open(name: &str) -> Result<Self> {
        let port = serialport::new(name, 115_200)
            .timeout(Duration::from_millis(100))
            .open()
            .map_err(|e| format!("the loader's port {name}: {e}"))?;
        let client = Client::open(port).map_err(|e| format!("{name}: {e}"))?;
        let board = client.board().unwrap_or(BOARD);
        if board != BOARD {
            return Err(format!(
                "the loader on {name} is on board {}; rockchip-run knows only {} (the Radxa \
                 ZERO 3W)",
                String::from_utf8_lossy(&board),
                String::from_utf8_lossy(&BOARD)
            ));
        }
        Ok(Self {
            client,
            name: name.to_owned(),
        })
    }

    /// Writes `data` at `address`, checked by CRC-32.
    pub fn write(&mut self, address: u64, data: &[u8]) -> Result<()> {
        let name = &self.name;
        self.client
            .write(address, data)
            .map_err(|e| format!("{name}: {e}"))
    }

    /// Runs the program at `address`. The loader then leaves USB.
    pub fn run(self, address: u64) -> Result<()> {
        let name = self.name;
        self.client.run(address).map_err(|e| format!("{name}: {e}"))
    }

    /// Stores the slot image of `length` bytes already written at `address`
    /// to the SD card's spare slot, to boot next on trial, saying how far it
    /// got each second. Returns the slot's index.
    pub fn store(&mut self, address: u64, length: u32) -> Result<u32> {
        let name = &self.name;
        self.client
            .store(address, length, |done| {
                eprintln!(
                    "rockchip-run: storing the slot: {} of {} KiB written",
                    done / 1024,
                    length / 1024
                );
            })
            .map_err(|e| format!("{name}: {e}"))
    }

    /// Boots the slot the card's boot log names. The loader then leaves USB.
    pub fn boot(self) -> Result<()> {
        let name = self.name;
        self.client.boot().map_err(|e| format!("{name}: {e}"))
    }
}
