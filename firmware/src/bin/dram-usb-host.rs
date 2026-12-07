//! The host port (the ZERO 3W's second USB-C port) as a USB 2 host, through
//! ferrix's xHCI driver ([`rockchip_hal::usb_host`]): starts the controller,
//! watches its root ports for 120 s, and enumerates whatever is plugged in.
//! An Android device it asks to become an Android Open Accessory peer
//! ([`rockchip_hal::aoa`]); when the device comes back in accessory mode, it
//! writes a greeting to its bulk OUT endpoint and prints what the app on the
//! other end writes back for 10 s.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    aoa::{self, Identity},
    loader, mmu, timer,
    uart::{CONSOLE_BAUD, Uart2},
    usb_host::{
        self, Timer, Uncached, Xhci,
        ferrix_usb_host::{
            Parts,
            host::{Data, Endpoint, Error, Host, Place, RootReset, Target},
            usb::{
                CONFIGURATION, Configuration, DEVICE, DeviceDescriptor, Setup, Speed,
                is_control_packet,
            },
            xhci::{Controller, area_bytes},
        },
    },
};

rockchip_hal::entry!(main);

/// How long to watch the ports.
const WATCH_US: u64 = 120_000_000;
/// The address the device gets.
const ADDRESS: u8 = 1;
/// How many one-second reads the accessory gets to answer.
const READS: u32 = 10;
/// How many one-second tries the greeting gets: the device takes it only
/// once an app has opened the accessory, which may wait for the user to
/// allow it.
const SENDS: u32 = 30;
/// What the board says it is.
const IDENTITY: Identity<'static> = Identity {
    manufacturer: "Zomp",
    model: "rockchip-hal",
    description: "rockchip-hal on a Radxa ZERO 3W",
    version: env!("FIRMWARE_VERSION"),
    uri: "https://github.com/zompinc/rockchip-hal",
    serial: "0",
};

/// A ferrix setup packet for an AOA request with `length` bytes of data.
fn setup(r: aoa::Request, length: usize) -> Setup {
    Setup {
        request_type: r.request_type,
        request: r.request,
        value: r.value,
        index: r.index,
        length: u16::try_from(length).unwrap_or(u16::MAX),
    }
}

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
    let Some(d) = DeviceDescriptor::parse(&bytes[..got]) else {
        writeln!(
            uart,
            "usb-host: port {port}: descriptor {:02x?}",
            &bytes[..got]
        )
        .ok();
        hc.release(&target);
        return Ok(());
    };
    writeln!(
        uart,
        "usb-host: port {port}: {speed:?} device {:04x}:{:04x}, class {:#04x}, control packets {}",
        d.vendor, d.product, d.class, d.max_packet
    )
    .ok();
    let result = if aoa::is_accessory(d.vendor, d.product) {
        accessory(hc, uart, &target)
    } else {
        ask_for_accessory_mode(hc, uart, &target)
    };
    hc.release(&target);
    result
}

/// Asks the device which AOA version it speaks; if any, sends the identity
/// and starts accessory mode, after which it leaves the bus and comes back.
fn ask_for_accessory_mode<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    target: &Target,
) -> Result<(), Error> {
    let mut version = [0u8; 2];
    match hc.control(target, &setup(aoa::GET_PROTOCOL, 2), Data::In(&mut version)) {
        Ok(2) if u16::from_le_bytes(version) >= 1 => {}
        Ok(n) => {
            writeln!(uart, "usb-host: no AOA: answered {n} bytes {version:02x?}").ok();
            return Ok(());
        }
        Err(e) => {
            writeln!(uart, "usb-host: no AOA: {e:?}").ok();
            return Ok(());
        }
    }
    writeln!(
        uart,
        "usb-host: AOA version {}",
        u16::from_le_bytes(version)
    )
    .ok();
    let mut buffer = [0u8; 128];
    for (index, text) in IDENTITY.strings() {
        let (request, n) = aoa::send_string(index, text, &mut buffer).ok_or(Error::TooLong)?;
        hc.control(target, &setup(request, n), Data::Out(&buffer[..n]))?;
    }
    hc.control(target, &setup(aoa::START, 0), Data::None)?;
    writeln!(
        uart,
        "usb-host: accessory mode started; the device comes back as one"
    )
    .ok();
    Ok(())
}

/// Talks to a device in accessory mode: configures it, writes a greeting to
/// its bulk OUT endpoint and prints what comes back.
fn accessory<H: Host>(hc: &mut H, uart: &mut Uart2, target: &Target) -> Result<(), Error> {
    let mut bytes = [0u8; 256];
    let got = hc.control(
        target,
        &Setup::get_descriptor(CONFIGURATION, 0, 0, 9),
        Data::In(&mut bytes[..9]),
    )?;
    let total = Configuration::total_length(&bytes[..got])
        .map_or(9, usize::from)
        .min(bytes.len());
    let got = hc.control(
        target,
        &Setup::get_descriptor(CONFIGURATION, 0, 0, u16::try_from(total).unwrap_or(9)),
        Data::In(&mut bytes[..total]),
    )?;
    let configuration = Configuration::parse(&bytes[..got]).ok_or(Error::Unsupported)?;
    let Some((inward, outward)) = configuration
        .interfaces()
        .iter()
        .find_map(|i| Some((i.bulk_in?, i.bulk_out?)))
    else {
        writeln!(uart, "usb-host: accessory: no bulk pair").ok();
        return Ok(());
    };
    hc.control(
        target,
        &Setup::set_configuration(configuration.value),
        Data::None,
    )?;
    let endpoint = |(number, max_packet): (u8, u16)| Endpoint {
        number,
        max_packet,
        interval: 0,
    };
    let pair = hc.open_bulk(target, &endpoint(inward), &endpoint(outward))?;
    writeln!(
        uart,
        "usb-host: accessory: bulk IN {:#04x}, OUT {:#04x}, {} byte packets",
        inward.0 | 0x80,
        outward.0,
        inward.1
    )
    .ok();
    let mut sent = Err(Error::Timeout);
    for _ in 0..SENDS {
        sent = hc.bulk(pair, Data::Out(b"hello from rockchip-hal\n"));
        if sent != Err(Error::Timeout) {
            break;
        }
    }
    writeln!(uart, "usb-host: accessory: sent {sent:?}").ok();
    let mut buffer = [0u8; 512];
    for _ in 0..READS {
        match hc.bulk(pair, Data::In(&mut buffer)) {
            Ok(n) => {
                let text = core::str::from_utf8(&buffer[..n]).unwrap_or("(not UTF-8)");
                writeln!(uart, "usb-host: accessory: got {n} bytes: {text}").ok();
            }
            Err(Error::Timeout) => {}
            Err(e) => {
                writeln!(uart, "usb-host: accessory: read failed: {e:?}").ok();
                break;
            }
        }
    }
    hc.close_bulk(pair);
    writeln!(uart, "usb-host: accessory: done").ok();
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
