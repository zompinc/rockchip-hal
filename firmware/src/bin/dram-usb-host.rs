//! The host port (the ZERO 3W's second USB-C port) as a USB 2 host, through
//! ferrix's xHCI driver ([`rockchip_hal::usb_host`]): starts the controller,
//! watches its root ports for 60 s, and enumerates whatever is plugged in:
//! its device descriptor, then the Android Open Accessory `GET_PROTOCOL`
//! request, which an Android device answers with the AOA version it speaks.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    loader, mmu, timer,
    uart::{CONSOLE_BAUD, Uart2},
    usb_host::{
        self, Timer, Uncached, Xhci,
        ferrix_usb_host::{
            Parts,
            host::{Data, Error, Host, Place, RootReset},
            usb::{DEVICE, DeviceDescriptor, Setup, Speed, is_control_packet},
            xhci::{Controller, area_bytes},
        },
    },
};

rockchip_hal::entry!(main);

/// How long to watch the ports.
const WATCH_US: u64 = 60_000_000;
/// The address the device gets.
const ADDRESS: u8 = 1;
/// AOA's `GET_PROTOCOL`: vendor, device to host, two bytes of version.
const AOA_GET_PROTOCOL: Setup = Setup {
    request_type: 0xC0,
    request: 51,
    value: 0,
    index: 0,
    length: 2,
};

fn main() -> ! {
    timer::init();
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} usb-host: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();
    usb_host::power_up();
    let Some(bytes) = area_bytes(&Xhci) else {
        writeln!(uart, "usb-host: failed: too many scratchpad pages").ok();
        end();
    };
    let Some(memory) = Uncached::take(bytes) else {
        writeln!(uart, "usb-host: failed: {bytes} bytes do not fit").ok();
        end();
    };
    let parts = Parts {
        registers: Xhci,
        memory,
        clock: Timer,
    };
    let mut hc = match Controller::start(parts) {
        Ok(c) => c,
        Err((error, _)) => {
            writeln!(uart, "usb-host: failed: {error:?}").ok();
            end();
        }
    };
    let root_ports = hc.ports();
    writeln!(
        uart,
        "usb-host: running, {root_ports} root ports, {bytes} bytes of memory"
    )
    .ok();
    for port in 0..root_ports {
        writeln!(
            uart,
            "usb-host: port {port}: {:#010x}",
            hc.root_port_raw(port)
        )
        .ok();
    }

    let until = timer::now_us() + WATCH_US;
    let mut seen = 0u32;
    while timer::now_us() < until {
        for port in 0..root_ports {
            let state = hc.root_port(port);
            let bit = 1 << port;
            if state.connected && seen & bit == 0 {
                seen |= bit;
                writeln!(uart, "usb-host: port {port}: connected").ok();
                timer::delay_us(100_000);
                match hc.reset_root_port(port) {
                    RootReset::Ready(speed) => {
                        hc.clear_root_changes(port);
                        if let Err(e) = enumerate(&mut hc, &mut uart, port, speed) {
                            writeln!(uart, "usb-host: port {port}: failed: {e:?}").ok();
                        }
                    }
                    other => {
                        writeln!(uart, "usb-host: port {port}: reset: {other:?}").ok();
                    }
                }
            } else if !state.connected && seen & bit != 0 {
                seen &= !bit;
                hc.clear_root_changes(port);
                writeln!(uart, "usb-host: port {port}: disconnected").ok();
            }
        }
        timer::delay_us(10_000);
    }
    let stopped = hc.shutdown().map(|_| ()).map_err(|_| ());
    writeln!(uart, "usb-host: done, stop {stopped:?}").ok();
    end();
}

/// Addresses the device on `port` and reads what it is; then asks whether it
/// speaks AOA.
fn enumerate<H: Host>(hc: &mut H, uart: &mut Uart2, port: u32, speed: Speed) -> Result<(), Error> {
    let place = Place {
        root_port: port,
        route: 0,
        speed,
        translator: None,
    };
    let mut target = hc.open(&place)?;
    let mut bytes = [0u8; 18];
    hc.control(
        &target,
        &Setup::get_descriptor(DEVICE, 0, 0, 8),
        Data::In(&mut bytes[..8]),
    )?;
    let max_packet = if is_control_packet(bytes[7]) {
        u16::from(bytes[7])
    } else {
        64
    };
    hc.assign(&mut target, ADDRESS, max_packet)?;
    let got = hc.control(
        &target,
        &Setup::get_descriptor(DEVICE, 0, 0, 18),
        Data::In(&mut bytes),
    )?;
    match DeviceDescriptor::parse(&bytes[..got]) {
        Some(d) => writeln!(
            uart,
            "usb-host: port {port}: {speed:?} device {:04x}:{:04x}, class {:#04x}, control packets {}",
            d.vendor, d.product, d.class, d.max_packet
        ),
        None => writeln!(uart, "usb-host: port {port}: descriptor {:02x?}", &bytes[..got]),
    }
    .ok();
    let mut version = [0u8; 2];
    match hc.control(&target, &AOA_GET_PROTOCOL, Data::In(&mut version)) {
        Ok(2) => writeln!(
            uart,
            "usb-host: port {port}: AOA version {}",
            u16::from_le_bytes(version)
        ),
        Ok(n) => writeln!(uart, "usb-host: port {port}: AOA answered {n} bytes"),
        Err(e) => writeln!(uart, "usb-host: port {port}: no AOA: {e:?}"),
    }
    .ok();
    hc.release(&target);
    Ok(())
}

/// Back to the resident loader, if there is one.
fn end() -> ! {
    Uart2::steal().flush();
    loader::exit();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    end();
}
