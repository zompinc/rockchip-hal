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
/// The transmit FIFO has room for a byte.
const USR_TFNF: u32 = 1 << 1;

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

    fn try_write_byte(self, byte: u8) -> bool {
        if mmio::read(self.base + USR) & USR_TFNF == 0 {
            return false;
        }
        mmio::write(self.base + RBR_THR_DLL, u32::from(byte));
        true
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

    /// Sends one byte if the transmit FIFO has room, without waiting:
    /// whether it went. For a program that must not stall, such as one
    /// streaming audio, whose rings outlast a byte but not a line.
    #[must_use]
    pub fn try_write_byte(&mut self, byte: u8) -> bool {
        self.regs.try_write_byte(byte)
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

/// Console output waiting for [`Uart2`], for a program that must not stall
/// on it: lines are written here, and [`Backlog::drain`] hands the UART
/// what its FIFO takes, between the program's other work. A line printed
/// in one go takes about 15 ms at 115,200 baud, longer than a USB audio
/// stream's queue lasts. What does not fit is dropped, and counted.
pub struct Backlog {
    bytes: [u8; 1024],
    start: usize,
    fill: usize,
    dropped: usize,
}

impl Backlog {
    /// Empty.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: [0; 1024],
            start: 0,
            fill: 0,
            dropped: 0,
        }
    }

    fn push(&mut self, byte: u8) {
        let capacity = self.bytes.len();
        if self.fill == capacity {
            self.dropped += 1;
            return;
        }
        self.bytes[(self.start + self.fill) % capacity] = byte;
        self.fill += 1;
    }

    /// Hand `uart` what its FIFO takes now, without waiting.
    pub fn drain(&mut self, uart: &mut Uart2) {
        while self.fill > 0 && uart.try_write_byte(self.bytes[self.start]) {
            self.start = (self.start + 1) % self.bytes.len();
            self.fill -= 1;
        }
    }

    /// Send everything waiting, waiting for `uart`: once nothing else
    /// needs the processor.
    pub fn finish(&mut self, uart: &mut Uart2) {
        while self.fill > 0 {
            uart.write_byte(self.bytes[self.start]);
            self.start = (self.start + 1) % self.bytes.len();
            self.fill -= 1;
        }
    }

    /// Bytes dropped because the backlog was full.
    #[must_use]
    pub const fn dropped(&self) -> usize {
        self.dropped
    }
}

impl Default for Backlog {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Write for Backlog {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                self.push(b'\r');
            }
            self.push(byte);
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

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UART receive error, line status {:#04x}", self.0)
    }
}

impl core::error::Error for LineError {}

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

#[cfg(feature = "embedded-io")]
mod io {
    //! UART1's halves as `embedded-io-async` byte streams. By default a
    //! read that finds nothing wakes itself at once, so the executor polls
    //! again: this works under any executor, busily. After
    //! [`Uart1Rx::use_interrupt`] it arms UART1's receive interrupt instead,
    //! and [`uart1_interrupt`] wakes it, so `exec::block_on` can sleep.

    use core::future::poll_fn;
    use core::sync::atomic::{AtomicBool, Ordering};
    use core::task::Poll;

    use super::{LineError, Regs, UART1_BASE, Uart1};
    use crate::{exec::WakerSlot, gic, mmio};

    /// `IER`: received data available, which with the FIFOs on also covers
    /// a character timeout (bit 0), and line status errors (bit 2).
    const IER_RX: u32 = 1 << 0;
    const IER_LINE_STATUS: u32 = 1 << 2;

    /// The reading task, woken by [`uart1_interrupt`].
    static RX_WAKER: WakerSlot = WakerSlot::new();
    /// Set by [`Uart1Rx::use_interrupt`].
    static INTERRUPT_DRIVEN: AtomicBool = AtomicBool::new(false);

    /// UART1's interrupt handler: call it from the GIC handler for
    /// [`gic::UART1`]. The interrupt is level-triggered, so it switches the
    /// receive interrupts off until the next read finds the FIFO empty
    /// again, then wakes the reader.
    pub fn uart1_interrupt() {
        mmio::write(UART1_BASE + super::IER_DLH, 0);
        RX_WAKER.wake();
    }

    /// UART1's receiving half.
    pub struct Uart1Rx {
        uart: Uart1,
    }

    /// UART1's sending half.
    pub struct Uart1Tx {
        regs: Regs,
    }

    impl Uart1 {
        /// Splits UART1 into halves that implement `embedded-io-async`'s
        /// `Read` and `Write`.
        #[must_use]
        pub fn split(self) -> (Uart1Rx, Uart1Tx) {
            (
                Uart1Rx { uart: self },
                Uart1Tx {
                    regs: Regs { base: UART1_BASE },
                },
            )
        }
    }

    impl Uart1Rx {
        /// Wait for received bytes with UART1's interrupt rather than by
        /// polling. Needs the GIC set up (`gic::init`) with a handler that
        /// calls [`uart1_interrupt`] for [`gic::UART1`], and interrupts
        /// unmasked.
        pub fn use_interrupt(&mut self) {
            INTERRUPT_DRIVEN.store(true, Ordering::Release);
            gic::enable(gic::UART1);
        }
    }

    impl embedded_io::Error for LineError {
        fn kind(&self) -> embedded_io::ErrorKind {
            embedded_io::ErrorKind::InvalidData
        }
    }

    impl embedded_io::ErrorType for Uart1Rx {
        type Error = LineError;
    }

    impl embedded_io::ErrorType for Uart1Tx {
        type Error = LineError;
    }

    impl embedded_io_async::Read for Uart1Rx {
        async fn read(&mut self, buf: &mut [u8]) -> Result<usize, LineError> {
            if buf.is_empty() {
                return Ok(0);
            }
            poll_fn(|cx| {
                let mut n = 0;
                while n < buf.len() {
                    match self.uart.read_byte() {
                        Ok(Some(b)) => {
                            buf[n] = b;
                            n += 1;
                        }
                        Ok(None) => break,
                        // The byte stream has a gap: what came before it
                        // is of no use either.
                        Err(e) => return Poll::Ready(Err(e)),
                    }
                }
                if n > 0 {
                    Poll::Ready(Ok(n))
                } else if INTERRUPT_DRIVEN.load(Ordering::Acquire) {
                    // Register first: a byte that arrives before the
                    // interrupt is armed still raises it, as it is level
                    // triggered.
                    RX_WAKER.register(cx.waker());
                    mmio::write(UART1_BASE + super::IER_DLH, IER_RX | IER_LINE_STATUS);
                    Poll::Pending
                } else {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            })
            .await
        }
    }

    // Writes wait for room in the transmit FIFO without yielding: at 1.5
    // Mbaud a byte takes under 7 us.
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the trait is async; sending never needs to wait long"
    )]
    impl embedded_io_async::Write for Uart1Tx {
        async fn write(&mut self, buf: &[u8]) -> Result<usize, LineError> {
            for &b in buf {
                self.regs.write_byte(b);
            }
            Ok(buf.len())
        }

        async fn flush(&mut self) -> Result<(), LineError> {
            self.regs.flush();
            Ok(())
        }
    }
}

#[cfg(feature = "embedded-io")]
pub use io::{Uart1Rx, Uart1Tx, uart1_interrupt};
