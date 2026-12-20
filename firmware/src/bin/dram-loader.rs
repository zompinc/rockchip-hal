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

use core::fmt::Write;
use rockchip_hal::{
    dram, loader, mmu,
    slots::{
        self, LAYOUT,
        ab_boot::{self, Slot, slot, storage::Blocks},
        ab_boot_loader::{
            BUSY, OK, REPLY_BYTES, STORE_FAILED,
            device::{self, Action, BusyTimer, Memory, Receiver},
            reply,
        },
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

/// The memory the PC may write: [`loader::AREAS`], through raw pointers,
/// with what was written kept to clean before running.
struct Ram {
    written: Written,
}

/// An address the protocol checked with [`loader::allowed`], which keeps
/// below 4 GiB.
fn at(address: u64) -> usize {
    usize::try_from(address).unwrap_or(0)
}

impl Memory for Ram {
    fn allowed(&self, address: u64, len: u64) -> bool {
        loader::allowed(address, len)
    }

    fn write(&mut self, address: u64, bytes: &[u8]) {
        // SAFETY: the protocol checked the range with `allowed`: memory
        // programs may use, which the loader is not in.
        #[allow(unsafe_code)]
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), at(address) as *mut u8, bytes.len());
        }
        self.written.add(at(address), bytes.len());
    }

    fn read(&self, address: u64, len: usize) -> &[u8] {
        // SAFETY: as for `write`; the PC wrote it there with WRITE.
        #[allow(unsafe_code)]
        unsafe {
            core::slice::from_raw_parts(at(address) as *const u8, len)
        }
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
    if cfg!(feature = "locked") {
        // Takes nothing over USB, so no USB host can run a program of its
        // own: updates come signed, through the program (UPDATE.BIN).
        writeln!(uart, "loader: locked").ok();
        boot_slot(&mut uart);
    }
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
    let mut rx = Receiver::new(loader::BOARD);
    let mut ram = Ram {
        written: Written::NONE,
    };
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
            let mut rest = &buffer[..n];
            while !rest.is_empty() {
                let (taken, action) = rx.feed(rest, &mut ram);
                rest = &rest[taken..];
                act(action, &ram, &mut uart, &mut controller, &mut port);
            }
        }
    }
}

/// Does what a command asks: sends its reply, and for some, more first or
/// after.
fn act(
    action: Action,
    ram: &Ram,
    uart: &mut Uart2,
    controller: &mut Controller<Dwc3, DmaArea, Timer>,
    port: &mut SerialPort,
) {
    match action {
        Action::None => {}
        Action::Reply(reply) => {
            controller.write(DATA_IN, &reply).ok();
        }
        Action::Wrote {
            address,
            length,
            reply,
        } => {
            writeln!(uart, "loader: wrote {length} bytes at {address:#x}").ok();
            controller.write(DATA_IN, &reply).ok();
        }
        Action::Run { entry, reply } => {
            writeln!(uart, "loader: running {entry:#x}").ok();
            controller.write(DATA_IN, &reply).ok();
            stop(controller, port, uart);
            run(at(entry), &ram.written, 0);
        }
        Action::Store { address, length } => {
            let image = ram.read(address, length as usize);
            let reply = store(image, uart, controller, port);
            controller.write(DATA_IN, &reply).ok();
        }
        Action::Boot(reply) => {
            controller.write(DATA_IN, &reply).ok();
            stop(controller, port, uart);
            boot_slot(uart);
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

/// Writes `image` to the card's spare slot (the one not confirmed), checks
/// it there and sets it to boot next on trial. Replies with the slot's
/// index. Serves USB as it goes, and sends the PC `BUSY` each second with
/// the bytes written so far: a large image takes longer than the PC waits
/// for a reply.
fn store(
    image: &[u8],
    uart: &mut Uart2,
    controller: &mut Controller<Dwc3, DmaArea, Timer>,
    port: &mut SerialPort,
) -> [u8; REPLY_BYTES] {
    let start = timer::now_us();
    let mut log = match slots::open() {
        Ok(log) => log,
        Err(e) => {
            writeln!(uart, "loader: store failed: {e}").ok();
            return reply(STORE_FAILED, 0);
        }
    };
    let spare = log.state().confirmed.other();
    let mut busy = BusyTimer::new(start);
    let stored = device::store(Blocks::new(log.storage()), &LAYOUT, spare, image, |done| {
        controller.on_interrupt(port).ok();
        if busy.due(timer::now_us()) {
            controller.write(DATA_IN, &reply(BUSY, done)).ok();
        }
    })
    .map_err(|e| writeln!(uart, "loader: store to slot {spare} failed: {e:?}").ok())
    .and_then(|blocks| {
        blocks
            .into_inner()
            .map_err(|e| writeln!(uart, "loader: store failed: {e}").ok())
    });
    if stored.is_err() {
        return reply(STORE_FAILED, 0);
    }
    if let Err(e) = log.try_slot(spare, TRIES) {
        writeln!(uart, "loader: boot log failed: {e}").ok();
        return reply(STORE_FAILED, 0);
    }
    writeln!(
        uart,
        "loader: stored {} bytes in slot {spare} in {} ms; it boots next, on trial",
        image.len(),
        (timer::now_us() - start) / 1000
    )
    .ok();
    reply(OK, u32::from(spare.index()))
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
    if cfg!(feature = "locked") {
        writeln!(uart, "loader: no slot boots, and locked: rewrite the card").ok();
        uart.flush();
        loop {
            timer::delay_us(1_000_000);
        }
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
    let confirmed = log.state().confirmed;
    let first = log
        .begin_boot()
        .map_err(|e| writeln!(uart, "loader: boot log failed: {e}").ok())
        .ok()?;
    // Locked, it falls back only to the confirmed slot: the other may hold
    // anything, such as an update that failed its check.
    let fallback = (!cfg!(feature = "locked") || first.other() == confirmed).then(|| first.other());
    for slot in core::iter::once(first).chain(fallback) {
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
