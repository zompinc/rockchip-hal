//! The Synopsys `DesignWare` 16550-compatible UARTs, polled.
//!
//! UART2 on its m0 pins is the console: pins 8 (TX) and 10 (RX) of the Radxa
//! ZERO 3W's 40-pin header, at 115,200 baud.

use core::fmt;

use crate::{grf, mmio};

/// Base address of UART2, the console.
pub const UART2_BASE: usize = 0xFE66_0000;

/// The console rate. Rockchip's blobs, U-Boot and Linux use 1,500,000, which
/// common adapters such as the original CP2102 cannot reach; 115,200 any can.
pub const CONSOLE_BAUD: u32 = 115_200;

/// UART2's clock. Nothing here sets it: this is the 24 MHz oscillator the
/// boot ROM leaves it on, which U-Boot's RK3568 debug UART also assumes
/// (`CONFIG_DEBUG_UART_CLOCK`). To be checked on the board.
const UART_CLOCK_HZ: u32 = 24_000_000;

// 16550 registers, 4 bytes apart.
const RBR_THR_DLL: usize = 0x00;
const IER_DLH: usize = 0x04;
const FCR: usize = 0x08;
const LCR: usize = 0x0C;
const LSR: usize = 0x14;
/// The `DesignWare` status register: bit 0 is set while the UART is busy,
/// when the divisor latch cannot be written.
const USR: usize = 0x7C;

const LCR_DLAB: u32 = 1 << 7;
const LCR_8N1: u32 = 0b11;
const LSR_DATA_READY: u32 = 1 << 0;
const LSR_THR_EMPTY: u32 = 1 << 5;
const LSR_TX_IDLE: u32 = 1 << 6;
const USR_BUSY: u32 = 1 << 0;

/// UART2, the console, polled.
pub struct Uart2 {
    base: usize,
    /// How many bytes of [`RESET_REQUEST`] have arrived in a row.
    reset_count: usize,
}

impl Uart2 {
    /// Routes UART2 to its m0 pins and sets it to `baud`, 8N1, with the FIFOs
    /// on.
    #[must_use]
    pub fn new(baud: u32) -> Self {
        grf::uart2_m0();

        let base = UART2_BASE;
        // The divisor rounds to nearest: 13 at 115,200 from 24 MHz, 0.2% fast;
        // 1 at 1.5 Mbaud, exact.
        let divisor = (UART_CLOCK_HZ + 8 * baud) / (16 * baud);
        while mmio::read(base + USR) & USR_BUSY != 0 {}
        mmio::write(base + LCR, LCR_DLAB);
        mmio::write(base + RBR_THR_DLL, divisor & 0xFF);
        mmio::write(base + IER_DLH, (divisor >> 8) & 0xFF);
        mmio::write(base + LCR, LCR_8N1);
        mmio::write(base + IER_DLH, 0);
        // Enable and clear both FIFOs.
        mmio::write(base + FCR, 0b111);
        Self {
            base,
            reset_count: 0,
        }
    }

    /// The console as `new` left it, for a panic handler that cannot reach
    /// the program's own `Uart2`.
    #[must_use]
    pub fn steal() -> Self {
        Self {
            base: UART2_BASE,
            reset_count: 0,
        }
    }

    /// Sends one byte, waiting for room in the transmit FIFO.
    pub fn write_byte(&mut self, byte: u8) {
        while mmio::read(self.base + LSR) & LSR_THR_EMPTY == 0 {}
        mmio::write(self.base + RBR_THR_DLL, u32::from(byte));
    }

    /// Returns a received byte, if one is waiting.
    #[must_use]
    pub fn read_byte(&mut self) -> Option<u8> {
        if mmio::read(self.base + LSR) & LSR_DATA_READY == 0 {
            return None;
        }
        Some((mmio::read(self.base + RBR_THR_DLL) & 0xFF) as u8)
    }

    /// Waits until every byte has left the transmitter.
    pub fn flush(&mut self) {
        while mmio::read(self.base + LSR) & LSR_TX_IDLE == 0 {}
    }

    /// Resets the chip if the host has sent [`RESET_REQUEST`], so
    /// `rockchip-run` can load the next program without a power cycle. Call
    /// it from the program's main loop; other received bytes are dropped.
    pub fn poll_reset_request(&mut self) {
        while let Some(byte) = self.read_byte() {
            if byte == RESET_REQUEST[0] {
                self.reset_count += 1;
                if self.reset_count == RESET_REQUEST.len() {
                    self.flush();
                    crate::cru::reset();
                }
            } else {
                self.reset_count = 0;
            }
        }
    }
}

/// The bytes `rockchip-run` sends to ask a running program to reset the chip.
pub const RESET_REQUEST: [u8; 3] = [0x04; 3];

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
