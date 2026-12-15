//! The resident loader ([`rockchip_hal::loader`]): stays at the top of DRAM,
//! shows up on USB as a serial port (`1209:0010`, serial number
//! `rockchip-hal-loader`), takes programs from `rockchip-run` over it and
//! runs them. A program that calls `loader::exit` (at its end, or in its
//! panic handler) resets core 0, which starts this program again.
//!
//! `rockchip-run` installs it through `dram-linux-boot`, which copies it to
//! `0x3F000000` (`link-loader.x`) and jumps to `_start`; an SD card made
//! with `rockchip-run --sd-image` does the same at power-up.
//!
//! It is also the boot-select for the SD card's program slots
//! ([`rockchip_hal::slots`]): at power-up, and when a program it booted
//! from a slot ends, it gives the PC [`PC_WAIT_US`] to send a command, then
//! boots the slot the card's boot log names. `STORE` writes a new slot from
//! the PC, and `BOOT` boots one at once. A program booted from a slot runs
//! under the watchdog ([`rockchip_hal::wdt`]), which it must feed; the
//! loader stops it whenever it starts.

#![no_std]
#![no_main]

use core::{cell::Cell, fmt::Write};
use rockchip_hal::{
    dram,
    loader::{
        self, BAD_COMMAND, BAD_CRC, BOOT, BUSY, BUSY_INTERVAL_US, HELLO, Header, OK, OUT_OF_RANGE,
        RUN, STORE, STORE_FAILED, WRITE,
    },
    mmu,
    slots::{
        self, LAYOUT, Ticking,
        ab_boot::{self, Slot, slot, storage::Blocks},
    },
    timer,
    uart::{CONSOLE_BAUD, Uart2},
    usb::{
        self, DmaArea, Dwc3, Timer,
        dwc3_device::{Controller, Parts, layout::AREA_BYTES},
        serial::{DATA_IN, DATA_OUT, SerialPort},
    },
    wdt,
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
/// How long the PC has to send a first command, at power-up or after a
/// program booted from a slot ends, before the loader boots a slot: long
/// enough for Windows to bind the port and `rockchip-run` to open it.
const PC_WAIT_US: u64 = 3_000_000;
/// How many boots a newly stored slot gets to confirm itself.
const TRIES: u8 = 3;
/// The watchdog's timeout for a program booted from a slot, at least.
const SLOT_WATCHDOG_S: u32 = 10;
/// How much of a slot image goes to the card at a time, so [`BUSY`] goes out
/// between pieces.
const STORE_PIECE: usize = 64 * 1024;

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
    const NONE: Self = Self([(usize::MAX, 0), (usize::MAX, 0)]);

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
    Store(Header),
    Boot([u8; 16]),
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
        HELLO => (NEW_HEADER, Action::Reply(loader::hello())),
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
        STORE => (NEW_HEADER, Action::Store(header)),
        BOOT => (NEW_HEADER, Action::Boot(loader::reply(OK, 0))),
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
    // A program booted from a slot left it running.
    wdt::stop();
    // Before `install`: whether this is a power-up or a program's end.
    let returned = loader::installed();
    let from_slot = loader::slot_boot();
    loader::install(_start as unsafe extern "C" fn() as usize);
    loader::set_slot_boot(false);
    // With no PC driving it, the board boots a slot after this.
    let mut boot_at = (!returned || from_slot).then(|| timer::now_us() + PC_WAIT_US);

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
    let mut written = Written::NONE;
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
            if boot_at.is_some_and(|at| timer::now_us() > at) {
                writeln!(uart, "loader: no PC; booting a slot").ok();
                stop(&mut controller, &mut port, &mut uart);
                boot_slot(&mut uart);
            }
            continue;
        }
        // A PC is there: it decides what runs.
        boot_at = None;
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
                    stop(&mut controller, &mut port, &mut uart);
                    run(entry, &written, 0);
                }
                Action::Store(header) => {
                    let reply = store(&header, &mut uart, &mut controller, &mut port);
                    controller.write(DATA_IN, &reply).ok();
                }
                Action::Boot(reply) => {
                    controller.write(DATA_IN, &reply).ok();
                    stop(&mut controller, &mut port, &mut uart);
                    boot_slot(&mut uart);
                }
            }
        }
    }
}

/// Stops the loader's USB device: first serves the PC until it has the last
/// reply and has closed the port (dropping DTR, a control request), so no
/// request is in flight when the controller stops.
fn stop(
    controller: &mut Controller<Dwc3, DmaArea, Timer>,
    port: &mut SerialPort,
    uart: &mut Uart2,
) {
    let until = timer::now_us() + CLOSE_PATIENCE_US;
    while (controller.pending(DATA_IN) > 0 || port.dtr()) && timer::now_us() < until {
        controller.on_interrupt(port).ok();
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
}

/// Writes the slot image `header` names in DRAM to the card's spare slot
/// (the one not confirmed), checks it there and sets it to boot next on
/// trial. Replies with the slot's index. Serves USB as it goes, and sends
/// the PC [`BUSY`] each [`BUSY_INTERVAL_US`] with the bytes written so far:
/// erasing NOR flash or a large image takes longer than the PC waits for a
/// reply.
fn store(
    header: &Header,
    uart: &mut Uart2,
    controller: &mut Controller<Dwc3, DmaArea, Timer>,
    port: &mut SerialPort,
) -> [u8; 16] {
    if header.length == 0 || !loader::allowed(header.address, u64::from(header.length)) {
        return loader::reply(OUT_OF_RANGE, 0);
    }
    let (Ok(at), Ok(len)) = (
        usize::try_from(header.address),
        usize::try_from(header.length),
    ) else {
        return loader::reply(OUT_OF_RANGE, 0);
    };
    // SAFETY: `allowed` checked the image lies in memory programs may use,
    // which the loader is not in, and the PC wrote it there with WRITE.
    #[allow(unsafe_code)]
    let image = unsafe { core::slice::from_raw_parts(at as *const u8, len) };
    let start = timer::now_us();
    let mut log = match slots::open() {
        Ok(log) => log,
        Err(e) => {
            writeln!(uart, "loader: store failed: {e}").ok();
            return loader::reply(STORE_FAILED, 0);
        }
    };
    let spare = log.state().confirmed.other();
    let progress = Cell::new(0);
    let mut busy_at = start + BUSY_INTERVAL_US;
    let tick = || {
        controller.on_interrupt(port).ok();
        if timer::now_us() >= busy_at {
            controller
                .write(DATA_IN, &loader::reply(BUSY, progress.get()))
                .ok();
            busy_at = timer::now_us() + BUSY_INTERVAL_US;
        }
    };
    let storage = Ticking::new(Blocks::new(log.storage()), tick);
    let mut writer = slot::SlotWriter::new(storage, &LAYOUT, spare);
    let written = image
        .chunks(STORE_PIECE)
        .try_for_each(|piece| {
            writer.write(piece)?;
            progress.set(writer.written());
            Ok(())
        })
        .and_then(|()| writer.finish())
        .map_err(|e| writeln!(uart, "loader: store to slot {spare} failed: {e:?}").ok())
        .and_then(|(storage, _)| {
            storage
                .into_inner()
                .into_inner()
                .map_err(|e| writeln!(uart, "loader: store failed: {e}").ok())
        });
    if written.is_err() {
        return loader::reply(STORE_FAILED, 0);
    }
    if let Err(e) = log.try_slot(spare, TRIES) {
        writeln!(uart, "loader: boot log failed: {e}").ok();
        return loader::reply(STORE_FAILED, 0);
    }
    writeln!(
        uart,
        "loader: stored {} bytes in slot {spare} in {} ms; it boots next, on trial",
        image.len(),
        (timer::now_us() - start) / 1000
    )
    .ok();
    loader::reply(OK, u32::from(spare.index()))
}

/// Boots the slot the card's boot log names, or the other if that one does
/// not load; with neither, starts the loader again to wait for the PC.
fn boot_slot(uart: &mut Uart2) -> ! {
    if let Some((slot, entry, written)) = load_slot(uart) {
        let ms = wdt::start(SLOT_WATCHDOG_S);
        writeln!(
            uart,
            "loader: booting slot {slot} at {entry:#x}, watchdog {ms} ms"
        )
        .ok();
        uart.flush();
        loader::set_slot_boot(true);
        run(entry, &written, ab_boot::handoff(slot));
    }
    writeln!(uart, "loader: no slot boots; waiting for the PC").ok();
    uart.flush();
    loader::exit();
}

/// Loads a slot's program and files to DRAM, checked by their digest: the
/// slot, its entry point and what was written.
fn load_slot(uart: &mut Uart2) -> Option<(Slot, usize, Written)> {
    let mut log = slots::open()
        .map_err(|e| writeln!(uart, "loader: no boot log: {e}").ok())
        .ok()?;
    let first = log
        .begin_boot()
        .map_err(|e| writeln!(uart, "loader: boot log failed: {e}").ok())
        .ok()?;
    for slot in [first, first.other()] {
        let mut written = Written::NONE;
        let loaded = slot::load(&mut Blocks::new(log.storage()), &LAYOUT, slot, |e| {
            let (addr, len) = (e.addr as usize, e.len as usize);
            written.add(addr, len);
            // SAFETY: the header check put the entry in the layout's load
            // range, DRAM below the loader that nothing else uses now.
            // Address 0, where programs start, is DRAM on this board.
            #[allow(unsafe_code)]
            unsafe {
                core::slice::from_raw_parts_mut(addr as *mut u8, len)
            }
        });
        match loaded {
            Ok(header) => return Some((slot, header.entry as usize, written)),
            Err(e) => {
                writeln!(uart, "loader: slot {slot} does not boot: {e:?}").ok();
                log.boot_failed(slot)
                    .map_err(|e| writeln!(uart, "loader: boot log failed: {e}").ok())
                    .ok()?;
            }
        }
    }
    None
}

/// Cleans what was written and the loader's own memory to DRAM, so nothing
/// the caches hold survives the next reset, then jumps to `entry` with the
/// MMU and caches off, as the boot ROM would, and `x0` in `x0`.
fn run(entry: usize, written: &Written, x0: u64) -> ! {
    written.clean();
    mmu::clean_to_poc(loader::BASE, loader::END - loader::BASE);
    // SAFETY: `entry` is a program just written and cleaned to memory, in
    // memory programs may use; it expects the MMU off, as the boot ROM
    // leaves it.
    #[allow(unsafe_code)]
    unsafe {
        mmu::leave(entry, [x0, 0, 0, 0])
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
