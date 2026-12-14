//! A USB audio headset on the OTG port that sends back what it hears: the
//! host's downlink, 48 kHz mono, comes back on the uplink. A PC plays into
//! "Call Recorder" and records from it at once, and hears its own audio
//! about 15 ms late, which tests the isochronous path both ways without a
//! microphone or a speaker on the board.
//!
//! The device is slaved to the host's frames: one uplink packet each
//! millisecond, of 48 samples, and feedback that asks for 48 a millisecond
//! back, so the loop neither fills nor drains. While the downlink is
//! closed the uplink sends silence.
//!
//! The console prints a line each second: packets each way, the samples
//! waiting in the loop, and intervals missed. Lines wait in [`Console`]
//! and go out a byte at a time between USB events: printed in one go, a
//! line takes about 15 ms at 115,200 baud, longer than the 12 ms the
//! isochronous rings hold, and the uplink ran dry once a second.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    loader, mmu, timer,
    uart::{CONSOLE_BAUD, Uart2},
    usb::{
        self, DmaArea, Dwc3, Timer,
        audio::{
            FEEDBACK_IN, Headset, MICROPHONE_IN, NOMINAL_FEEDBACK, SAMPLE_BYTES,
            SAMPLES_PER_PACKET, SPEAKER_OUT, feedback,
        },
        ferrix_dwc3::{Controller, Parts, layout::AREA_BYTES},
    },
};

rockchip_hal::entry!(main);

/// Ten minutes, long enough for a call.
const RUN_US: u64 = 600_000_000;
const REPORT_US: u64 = 1_000_000;
/// The loop's samples: 100 ms.
const LOOP_SAMPLES: usize = 4800;
/// What the loop holds before the uplink starts taking from it: 10 ms, so
/// jitter between the host's packets does not empty it.
const PRIME_SAMPLES: usize = 480;

#[repr(C, align(4096))]
struct Area([u8; AREA_BYTES]);

static mut AREA: Area = Area([0; AREA_BYTES]);

/// Console output waiting to go: what does not fit is dropped, and the
/// drop counted, rather than wait for the UART.
struct Console {
    bytes: [u8; 1024],
    start: usize,
    fill: usize,
    dropped: usize,
}

impl Console {
    const fn new() -> Self {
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

    /// Hand the UART what its FIFO takes now, without waiting.
    fn drain(&mut self, uart: &mut Uart2) {
        while self.fill > 0 && uart.try_write_byte(self.bytes[self.start]) {
            self.start = (self.start + 1) % self.bytes.len();
            self.fill -= 1;
        }
    }

    /// Send everything waiting, waiting for the UART: once streaming is
    /// over.
    fn finish(&mut self, uart: &mut Uart2) {
        while self.fill > 0 {
            uart.write_byte(self.bytes[self.start]);
            self.start = (self.start + 1) % self.bytes.len();
            self.fill -= 1;
        }
    }
}

impl Write for Console {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                self.push(b'\r');
            }
            self.push(byte);
        }
        Ok(())
    }
}

/// The samples heard and not yet sent back, as bytes.
struct Loop {
    bytes: [u8; LOOP_SAMPLES * SAMPLE_BYTES],
    start: usize,
    fill: usize,
    primed: bool,
    dropped: usize,
}

impl Loop {
    const fn new() -> Self {
        Self {
            bytes: [0; LOOP_SAMPLES * SAMPLE_BYTES],
            start: 0,
            fill: 0,
            primed: false,
            dropped: 0,
        }
    }

    fn clear(&mut self) {
        self.start = 0;
        self.fill = 0;
        self.primed = false;
    }

    fn push(&mut self, data: &[u8]) {
        let capacity = self.bytes.len();
        for &byte in data {
            if self.fill == capacity {
                self.dropped += 1;
                continue;
            }
            self.bytes[(self.start + self.fill) % capacity] = byte;
            self.fill += 1;
        }
        self.primed |= self.fill >= PRIME_SAMPLES * SAMPLE_BYTES;
    }

    /// Fill `out` from the loop, silence where it has nothing.
    fn take(&mut self, out: &mut [u8]) {
        let capacity = self.bytes.len();
        for byte in out.iter_mut() {
            if self.primed && self.fill > 0 {
                *byte = self.bytes[self.start];
                self.start = (self.start + 1) % capacity;
                self.fill -= 1;
            } else {
                *byte = 0;
            }
        }
        if self.fill == 0 {
            self.primed = false;
        }
    }
}

static mut LOOP: Loop = Loop::new();

#[allow(clippy::too_many_lines, reason = "one program's loop, as the others")]
fn main() -> ! {
    timer::init();
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} dram-usb-audio: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();

    if let Err(status) = usb::stop_boot_rom_device() {
        writeln!(
            uart,
            "usb-audio: failed: the boot ROM's device did not halt, DSTS {status:#010x}"
        )
        .ok();
        idle();
    }

    #[allow(unsafe_code)]
    // SAFETY: the one reference to the area, taken once, before anything
    // else could.
    let area: &'static mut [u8] = unsafe { &mut (*core::ptr::addr_of_mut!(AREA)).0 };
    #[allow(unsafe_code)]
    // SAFETY: as above, for the loop.
    let echo: &'static mut Loop = unsafe { &mut *core::ptr::addr_of_mut!(LOOP) };
    let parts = Parts {
        registers: Dwc3,
        memory: DmaArea::new(area),
        clock: Timer,
    };
    let mut controller = match Controller::start(parts) {
        Ok(c) => c,
        Err((error, _parts)) => {
            writeln!(uart, "usb-audio: failed: {error:?}").ok();
            idle();
        }
    };
    writeln!(uart, "usb-audio: running, waiting for the host").ok();

    let mut headset = Headset::new("rockchip-hal");
    let mut console = Console::new();
    let mut packet = [0u8; 128];
    let (mut heard, mut said, mut empty) = (0u32, 0u32, 0u32);
    let mut next_report = timer::now_us() + REPORT_US;
    let end = timer::now_us() + RUN_US;
    while timer::now_us() < end {
        let notice = match controller.on_interrupt(&mut headset) {
            Ok(n) => n,
            Err(error) => {
                console.finish(&mut uart);
                writeln!(uart, "usb-audio: failed: {error:?}").ok();
                idle();
            }
        };
        if let Some(speed) = notice.connected {
            writeln!(console, "usb-audio: connected at {speed:?}").ok();
        }
        if notice.disconnected {
            writeln!(console, "usb-audio: disconnected").ok();
        }
        if notice.configuration {
            writeln!(console, "usb-audio: configured {}", headset.is_configured()).ok();
        }
        if notice.interface {
            writeln!(
                console,
                "usb-audio: downlink {}, uplink {}",
                if headset.speaker_open() {
                    "open"
                } else {
                    "closed"
                },
                if headset.microphone_open() {
                    "open"
                } else {
                    "closed"
                },
            )
            .ok();
            if !headset.speaker_open() {
                echo.clear();
            }
        }

        // The downlink, into the loop.
        loop {
            match controller.iso_read(SPEAKER_OUT, &mut packet) {
                Ok(Some(length)) => {
                    heard += 1;
                    empty += u32::from(length == 0);
                    echo.push(&packet[..length]);
                }
                Ok(None) => break,
                Err(error) => {
                    writeln!(console, "usb-audio: downlink failed: {error:?}").ok();
                    break;
                }
            }
        }
        // The feedback: 48 samples a millisecond.
        let (rate, rate_bytes) = feedback(headset.speed(), NOMINAL_FEEDBACK);
        while controller.iso_space(FEEDBACK_IN) > 0 {
            if !matches!(
                controller.iso_write(FEEDBACK_IN, &rate[..rate_bytes]),
                Ok(true)
            ) {
                break;
            }
        }
        // The uplink, from the loop.
        let bytes = SAMPLES_PER_PACKET * SAMPLE_BYTES;
        while controller.iso_space(MICROPHONE_IN) > 0 {
            echo.take(&mut packet[..bytes]);
            match controller.iso_write(MICROPHONE_IN, &packet[..bytes]) {
                Ok(true) => said += 1,
                Ok(false) => break,
                Err(error) => {
                    writeln!(console, "usb-audio: uplink failed: {error:?}").ok();
                    break;
                }
            }
        }

        console.drain(&mut uart);

        if timer::now_us() >= next_report {
            next_report += REPORT_US;
            if headset.speaker_open() || headset.microphone_open() {
                writeln!(
                    console,
                    "usb-audio: heard {heard} ({empty} empty), said {said}, loop {} samples, \
                     dropped {}, missed down {} feedback {} up {}",
                    echo.fill / SAMPLE_BYTES,
                    echo.dropped / SAMPLE_BYTES,
                    controller.iso_missed(SPEAKER_OUT),
                    controller.iso_missed(FEEDBACK_IN),
                    controller.iso_missed(MICROPHONE_IN),
                )
                .ok();
            }
        }
    }
    let stopped = controller.stop();
    console.finish(&mut uart);
    if console.dropped > 0 {
        writeln!(uart, "usb-audio: {} console bytes dropped", console.dropped).ok();
    }
    writeln!(
        uart,
        "usb-audio: done, heard {heard}, said {said}, stop {stopped:?}"
    )
    .ok();
    idle();
}

fn idle() -> ! {
    Uart2::steal().flush();
    loader::exit();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    idle();
}
