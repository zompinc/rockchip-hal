//! The OTG port as a USB serial port (CDC-ACM, `1209:0010`, "rockchip-hal
//! console") that echoes what it receives: takes the controller over from
//! the boot ROM's device, runs ferrix's DWC3 driver with this crate's
//! serial port function on it for two minutes, and logs each step and event
//! on the console.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    loader, mmu, timer,
    uart::{CONSOLE_BAUD, Uart2},
    usb::{
        self, DmaArea, Dwc3, Timer,
        ferrix_dwc3::{Controller, Parts, layout::AREA_BYTES},
        serial::{DATA_IN, DATA_OUT, SerialPort},
    },
};

rockchip_hal::entry!(main);

/// How long the port runs.
const RUN_US: u64 = 120_000_000;

/// The controller's memory: page-aligned, as the driver needs.
#[repr(C, align(4096))]
struct Area([u8; AREA_BYTES]);

static mut AREA: Area = Area([0; AREA_BYTES]);

fn main() -> ! {
    timer::init();
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} dram-usb-serial: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();

    match usb::stop_boot_rom_device() {
        Ok(()) => writeln!(uart, "usb-serial: boot ROM's device stopped"),
        Err(status) => {
            writeln!(
                uart,
                "usb-serial: failed: the boot ROM's device did not halt, DSTS {status:#010x}"
            )
            .ok();
            idle();
        }
    }
    .ok();

    // SAFETY: the only reference to `AREA`, taken once.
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
            writeln!(uart, "usb-serial: failed: {error:?}").ok();
            idle();
        }
    };
    writeln!(uart, "usb-serial: running, waiting for the host").ok();

    let mut port = SerialPort::new("rockchip-hal");
    let mut buffer = [0u8; 512];
    let mut echoed = 0usize;
    let end = timer::now_us() + RUN_US;
    while timer::now_us() < end {
        let notice = match controller.on_interrupt(&mut port) {
            Ok(n) => n,
            Err(error) => {
                writeln!(uart, "usb-serial: failed: {error:?}").ok();
                idle();
            }
        };
        if notice.reset {
            writeln!(uart, "usb-serial: bus reset").ok();
        }
        if let Some(speed) = notice.connected {
            writeln!(uart, "usb-serial: connected at {speed:?}").ok();
        }
        if notice.disconnected {
            writeln!(uart, "usb-serial: disconnected").ok();
        }
        if notice.configuration {
            writeln!(uart, "usb-serial: configured {}", port.is_configured()).ok();
        }
        if notice.suspended {
            writeln!(uart, "usb-serial: suspended").ok();
        }
        if notice.received {
            match controller.read(DATA_OUT, &mut buffer) {
                Ok(n) if n > 0 => {
                    if controller.write(DATA_IN, &buffer[..n]).is_ok() {
                        echoed += n;
                        writeln!(uart, "usb-serial: echoed {n} bytes ({echoed} in all)").ok();
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    writeln!(uart, "usb-serial: read failed: {error:?}").ok();
                }
            }
        }
    }
    let stopped = controller.stop();
    writeln!(
        uart,
        "usb-serial: done, {echoed} bytes echoed, stop {stopped:?}"
    )
    .ok();
    idle();
}

/// Back to the resident loader, if there is one, once the console has
/// printed everything.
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
