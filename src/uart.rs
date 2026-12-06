//! The Synopsys `DesignWare` 16550-compatible UARTs, polled.
//!
//! UART2 on its m0 pins is the console: pins 8 (TX) and 10 (RX) of the Radxa
//! ZERO 3W's 40-pin header, at 115,200 baud. UART1 on its m0 pins carries the
//! Wi-Fi module's Bluetooth HCI, with RTS and CTS.

use core::fmt;

use crate::{cru, grf, mmio};

/// Base address of UART1, the Bluetooth HCI.
pub const UART1_BASE: usize = 0xFE65_0000;
/// Base address of UART2, the console.
pub const UART2_BASE: usize = 0xFE66_0000;

/// The console rate. Rockchip's blobs, U-Boot and Linux use 1,500,000, which
/// common adapters such as the original CP2102 cannot reach; 115,200 any can.
pub const CONSOLE_BAUD: u32 = 115_200;

/// The UARTs' clock: the 24 MHz oscillator, which `new` selects.
const UART_CLOCK_HZ: u32 = 24_000_000;

// 16550 registers, 4 bytes apart.
const RBR_THR_DLL: usize = 0x00;
const IER_DLH: usize = 0x04;
const FCR: usize = 0x08;
const LCR: usize = 0x0C;
const MCR: usize = 0x10;
const LSR: usize = 0x14;
/// The `DesignWare` status register: bit 0 is set while the UART is busy,
/// when the divisor latch cannot be written.
const USR: usize = 0x7C;

const LCR_DLAB: u32 = 1 << 7;
const LCR_8N1: u32 = 0b11;
/// FIFOs on and both cleared.
const FCR_FIFOS: u32 = 0b111;
/// Receive FIFO trigger at half full (bits 7:6 = 2): with automatic flow
/// control, RTS goes inactive there, leaving room for what is in flight.
const FCR_RX_HALF: u32 = 2 << 6;
/// `MCR`: RTS (bit 1) with automatic flow control (bit 5): the UART drops RTS
/// while its receive FIFO is at the trigger level, and sends only while CTS
/// is active.
const MCR_RTS: u32 = 1 << 1;
const MCR_AFCE: u32 = 1 << 5;
const LSR_DATA_READY: u32 = 1 << 0;
/// Overrun, parity, framing errors and break.
const LSR_ERRORS: u32 = 0b1_1110;
const LSR_THR_EMPTY: u32 = 1 << 5;
const LSR_TX_IDLE: u32 = 1 << 6;
const USR_BUSY: u32 = 1 << 0;

/// The registers of one UART, behind the per-UART types.
#[derive(Clone, Copy)]
struct Regs {
    base: usize,
}

impl Regs {
    /// Sets the rate, 8N1, the FIFOs and the modem control register.
    fn setup(self, baud: u32, fcr: u32, mcr: u32) {
        // The divisor rounds to nearest: 13 at 115,200 from 24 MHz, 0.2%
        // fast; 1 at 1.5 Mbaud, exact.
        let divisor = (UART_CLOCK_HZ + 8 * baud) / (16 * baud);
        while mmio::read(self.base + USR) & USR_BUSY != 0 {}
        mmio::write(self.base + LCR, LCR_DLAB);
        mmio::write(self.base + RBR_THR_DLL, divisor & 0xFF);
        mmio::write(self.base + IER_DLH, (divisor >> 8) & 0xFF);
        mmio::write(self.base + LCR, LCR_8N1);
        mmio::write(self.base + IER_DLH, 0);
        mmio::write(self.base + FCR, fcr);
        mmio::write(self.base + MCR, mcr);
    }

    fn write_byte(self, byte: u8) {
        while mmio::read(self.base + LSR) & LSR_THR_EMPTY == 0 {}
        mmio::write(self.base + RBR_THR_DLL, u32::from(byte));
    }

    fn read_byte(self) -> Option<u8> {
        if mmio::read(self.base + LSR) & LSR_DATA_READY == 0 {
            return None;
        }
        Some((mmio::read(self.base + RBR_THR_DLL) & 0xFF) as u8)
    }

    fn flush(self) {
        while mmio::read(self.base + LSR) & LSR_TX_IDLE == 0 {}
    }
}

/// UART2, the console, polled.
pub struct Uart2 {
    regs: Regs,
}

impl Uart2 {
    /// Routes UART2 to its m0 pins and sets it to `baud`, 8N1, with the FIFOs
    /// on.
    #[must_use]
    pub fn new(baud: u32) -> Self {
        cru::uart2_clock_24m();
        grf::uart2_m0();
        let regs = Regs { base: UART2_BASE };
        regs.setup(baud, FCR_FIFOS, 0);
        Self { regs }
    }

    /// The console as `new` left it, for a panic handler that cannot reach
    /// the program's own `Uart2`.
    #[must_use]
    pub fn steal() -> Self {
        Self {
            regs: Regs { base: UART2_BASE },
        }
    }

    /// Sends one byte, waiting for room in the transmit FIFO.
    pub fn write_byte(&mut self, byte: u8) {
        self.regs.write_byte(byte);
    }

    /// Returns a received byte, if one is waiting.
    #[must_use]
    pub fn read_byte(&mut self) -> Option<u8> {
        self.regs.read_byte()
    }

    /// Waits until every byte has left the transmitter.
    pub fn flush(&mut self) {
        self.regs.flush();
    }
}

impl fmt::Write for Uart2 {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(byte);
        }
        Ok(())
    }
}

/// A receive error the UART reported: the byte with it is lost or wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineError(
    /// The line status bits: 1 overrun, 2 parity, 3 framing, 4 break.
    pub u8,
);

/// UART1, the Bluetooth HCI, polled, with hardware flow control.
pub struct Uart1 {
    regs: Regs,
}

impl Uart1 {
    /// Routes UART1 to its m0 pins and sets it to `baud`, 8N1, with the FIFOs
    /// on and RTS and CTS flow control.
    #[must_use]
    pub fn new(baud: u32) -> Self {
        cru::uart1_clock_24m();
        grf::uart1_m0();
        let regs = Regs { base: UART1_BASE };
        regs.setup(baud, FCR_FIFOS | FCR_RX_HALF, MCR_RTS | MCR_AFCE);
        Self { regs }
    }

    /// Sends one byte, waiting for room in the transmit FIFO.
    pub fn write_byte(&mut self, byte: u8) {
        self.regs.write_byte(byte);
    }

    /// Sends `bytes`.
    pub fn write_all(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.regs.write_byte(b);
        }
    }

    /// Returns a received byte, if one is waiting.
    ///
    /// # Errors
    ///
    /// The UART flagged the byte, or bytes before it, as lost or malformed.
    pub fn read_byte(&mut self) -> Result<Option<u8>, LineError> {
        let lsr = mmio::read(self.regs.base + LSR);
        if lsr & LSR_ERRORS != 0 {
            // Reading LSR cleared the flags; drop the byte they came with.
            let _ = self.regs.read_byte();
            return Err(LineError((lsr & LSR_ERRORS) as u8));
        }
        Ok(self.regs.read_byte())
    }

    /// Waits until every byte has left the transmitter.
    pub fn flush(&mut self) {
        self.regs.flush();
    }
}
