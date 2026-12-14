//! The resident loader ([`rockchip_hal::loader`]): stays at the top of DRAM,
//! shows up on USB as a serial port (`1209:0010`, serial number
//! `rockchip-hal-loader`), takes programs from `rockchip-run` over it and
//! runs them. A program that calls `loader::exit` (at its end, or in its
//! panic handler) resets core 0, which starts this program again.
//!
//! `rockchip-run` installs it through `dram-linux-boot`, which copies it to
//! `0x3F000000` (`link-loader.x`) and jumps to `_start`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    dram,
    loader::{self, BAD_COMMAND, BAD_CRC, HELLO, Header, OK, OUT_OF_RANGE, RUN, VERSION, WRITE},
    mmu, timer,
    uart::{CONSOLE_BAUD, Uart2},
    usb::{
        self, DmaArea, Dwc3, Timer,
        dwc3_device::{Controller, Parts, layout::AREA_BYTES},
        serial::{DATA_IN, DATA_OUT, SerialPort},
    },
};

rockchip_hal::entry!(main);

/// The controller's memory: page-aligned, as the driver needs.
#[repr(C, align(4096))]
struct Area([u8; AREA_BYTES]);

static mut AREA: Area = Area([0; AREA_BYTES]);

#[allow(unsafe_code)]
unsafe extern "C" {
    /// The runtime's entry, where a reset of core 0 comes back to.
    fn _start();
}

/// How long the PC may take to read the reply to RUN and close the port
/// before the loader stops USB anyway.
const CLOSE_PATIENCE_US: u64 = 500_000;

/// What the bytes from the host are building.
enum Rx {
    /// A header, `got` bytes of it so far.
    Header {
        got: usize,
        bytes: [u8; Header::BYTES],
    },
    /// A write's payload: `done` bytes of `header.length` so far, and their
    /// CRC; `keep` false to read past one that was refused.
    Payload {
        header: Header,
        done: u32,
        crc: u32,
        keep: bool,
    },
}

const NEW_HEADER: Rx = Rx::Header {
    got: 0,
    bytes: [0; Header::BYTES],
};

/// The lowest and highest addresses written, per area, to clean before
/// running.
struct Written([(usize, usize); 2]);

impl Written {
    fn add(&mut self, address: usize, len: usize) {
        for (i, &(start, end)) in loader::AREAS.iter().enumerate() {
            if (start..end).contains(&address) {
                let (lo, hi) = &mut self.0[i];
                *lo = (*lo).min(address);
                *hi = (*hi).max(address + len);
            }
        }
    }

    fn clean(&self) {
        for &(lo, hi) in &self.0 {
            if lo < hi {
                mmu::clean_to_poc(lo, hi - lo);
            }
        }
    }
}

/// What a command asks of the main loop.
enum Action {
    None,
    Reply([u8; 16]),
    Run(usize, [u8; 16]),
}

/// Takes `bytes` from the host; returns what to do once all are taken.
fn feed(rx: &mut Rx, bytes: &[u8], written: &mut Written, uart: &mut Uart2) -> Action {
    let mut action = Action::None;
    let mut rest = bytes;
    while !rest.is_empty() {
        match rx {
            Rx::Header { got, bytes } => {
                let n = (Header::BYTES - *got).min(rest.len());
                bytes[*got..*got + n].copy_from_slice(&rest[..n]);
                *got += n;
                rest = &rest[n..];
                if *got == Header::BYTES {
                    let parsed = Header::parse(bytes);
                    let (next, a) = command(parsed, uart);
                    *rx = next;
                    if !matches!(a, Action::None) {
                        action = a;
                    }
                }
            }
            Rx::Payload {
                header,
                done,
                crc,
                keep,
            } => {
                let left = (header.length - *done) as usize;
                let n = left.min(rest.len());
                let chunk = &rest[..n];
                if *keep {
                    let at = usize::try_from(header.address).unwrap_or(0) + *done as usize;
                    // SAFETY: `loader::allowed` checked the whole write lies
                    // in memory programs may use, which the loader is not in.
                    #[allow(unsafe_code)]
                    unsafe {
                        core::ptr::copy_nonoverlapping(chunk.as_ptr(), at as *mut u8, n);
                    }
                    written.add(at, n);
                    *crc = loader::crc32(*crc, chunk);
                }
                #[allow(clippy::cast_possible_truncation, reason = "n <= length, a u32")]
                {
                    *done += n as u32;
                }
                rest = &rest[n..];
                if *done == header.length {
                    action = Action::Reply(if !*keep {
                        loader::reply(OUT_OF_RANGE, 0)
                    } else if *crc == header.crc {
                        writeln!(
                            uart,
                            "loader: wrote {} bytes at {:#x}",
                            header.length, header.address
                        )
                        .ok();
                        loader::reply(OK, *crc)
                    } else {
                        loader::reply(BAD_CRC, *crc)
                    });
                    *rx = NEW_HEADER;
                }
            }
        }
    }
    action
}

/// Acts on a header: the next state, and what to reply.
fn command(parsed: Result<Header, u32>, uart: &mut Uart2) -> (Rx, Action) {
    let header = match parsed {
        Ok(h) => h,
        Err(status) => return (NEW_HEADER, Action::Reply(loader::reply(status, 0))),
    };
    match header.command {
        HELLO => (NEW_HEADER, Action::Reply(loader::reply(OK, VERSION))),
        WRITE => {
            let keep = loader::allowed(header.address, u64::from(header.length));
            if header.length == 0 {
                let status = if keep { OK } else { OUT_OF_RANGE };
                return (NEW_HEADER, Action::Reply(loader::reply(status, 0)));
            }
            (
                Rx::Payload {
                    header,
                    done: 0,
                    crc: 0,
                    keep,
                },
                Action::None,
            )
        }
        RUN => match usize::try_from(header.address) {
            Ok(entry) if loader::allowed(header.address, 4) => {
                writeln!(uart, "loader: running {entry:#x}").ok();
                (NEW_HEADER, Action::Run(entry, loader::reply(OK, 0)))
            }
            _ => (NEW_HEADER, Action::Reply(loader::reply(OUT_OF_RANGE, 0))),
        },
        _ => (NEW_HEADER, Action::Reply(loader::reply(BAD_COMMAND, 0))),
    }
}

fn main() -> ! {
    timer::init();
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} loader: at {:#x}, EL{}",
        env!("FIRMWARE_VERSION"),
        loader::BASE,
        timer::current_el()
    )
    .ok();
    loader::install(_start as unsafe extern "C" fn() as usize);

    // The boot ROM's device, or the last program's, may still be running.
    if let Err(status) = usb::stop_boot_rom_device() {
        writeln!(
            uart,
            "loader: failed: USB did not halt, DSTS {status:#010x}"
        )
        .ok();
        loader::exit();
    }
    // Booted from an SD card the boot ROM did neither.
    dram::open_firewall();
    usb::set_up_phy();
    // SAFETY: the only reference to `AREA`, taken once per start.
    #[allow(unsafe_code)]
    let area: &'static mut [u8] = unsafe { &mut (*core::ptr::addr_of_mut!(AREA)).0 };
    let parts = Parts {
        registers: Dwc3,
        memory: DmaArea::new(area),
        clock: Timer,
    };
    let mut controller = match Controller::start(parts) {
        Ok(c) => c,
        Err((error, _parts)) => {
            writeln!(uart, "loader: failed: {error:?}").ok();
            idle();
        }
    };
    writeln!(uart, "loader: ready").ok();

    let mut port = SerialPort::new("rockchip-hal-loader");
    let mut rx = NEW_HEADER;
    let mut written = Written([(usize::MAX, 0), (usize::MAX, 0)]);
    let mut buffer = [0u8; 512];
    loop {
        let notice = match controller.on_interrupt(&mut port) {
            Ok(n) => n,
            Err(error) => {
                writeln!(uart, "loader: failed: {error:?}").ok();
                idle();
            }
        };
        if !notice.received {
            continue;
        }
        loop {
            let n = match controller.read(DATA_OUT, &mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(error) => {
                    writeln!(uart, "loader: read failed: {error:?}").ok();
                    break;
                }
            };
            match feed(&mut rx, &buffer[..n], &mut written, &mut uart) {
                Action::None => {}
                Action::Reply(reply) => {
                    controller.write(DATA_IN, &reply).ok();
                }
                Action::Run(entry, reply) => {
                    controller.write(DATA_IN, &reply).ok();
                    // Serve the PC until it has the reply and has closed the
                    // port (dropping DTR, a control request), so no request
                    // is in flight when the controller stops.
                    let until = timer::now_us() + CLOSE_PATIENCE_US;
                    while (controller.pending(DATA_IN) > 0 || port.dtr()) && timer::now_us() < until
                    {
                        controller.on_interrupt(&mut port).ok();
                    }
                    // Long enough for the last packet to leave.
                    timer::delay_us(2_000);
                    let stopped = controller.stop();
                    if stopped.is_err() {
                        let forced = usb::stop_boot_rom_device();
                        writeln!(
                            uart,
                            "loader: USB did not stop: {stopped:?}; reset: {forced:?}"
                        )
                        .ok();
                    }
                    run(entry, &written);
                }
            }
        }
    }
}

/// Cleans what was written and the loader's own memory to DRAM, so nothing
/// the caches hold survives the next reset, then jumps to `entry` with the
/// MMU and caches off, as the boot ROM would.
fn run(entry: usize, written: &Written) -> ! {
    written.clean();
    mmu::clean_to_poc(loader::BASE, loader::END - loader::BASE);
    // SAFETY: `entry` is a program just written and cleaned to memory, in
    // memory programs may use; it expects the MMU off, as the boot ROM
    // leaves it.
    #[allow(unsafe_code)]
    unsafe {
        mmu::leave(entry, [0; 4])
    }
}

/// Starts the loader again, through the same core reset that programs come
/// back by: a USB error or a panic must not leave the board off USB, which
/// only a hibernate would undo. After a pause, so a fault that repeats does
/// not flood the console.
fn idle() -> ! {
    timer::delay_us(1_000_000);
    Uart2::steal().flush();
    loader::exit();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\nloader: panic: {info}").ok();
    idle();
}
