//! The host port (the ZERO 3W's second USB-C port) as a USB 2 host, through
//! ferrix's xHCI driver ([`rockchip_hal::usb_host`]): starts the controller,
//! watches the port for 120 s, and enumerates whatever is plugged in, hubs
//! and what is behind them included. Each device's interfaces are printed.
//! An Android device it asks to become an Android Open Accessory peer
//! ([`rockchip_hal::aoa`]); when the device comes back in accessory mode, it
//! writes a greeting to its bulk OUT endpoint and prints what the app on the
//! other end writes back.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    aoa::{self, Identity},
    loader, mmu, timer, typec,
    uart::{CONSOLE_BAUD, Uart2},
    usb_host::{
        self, Timer, Uncached, Xhci,
        ferrix_usb_host::{
            Parts,
            host::{Data, Endpoint, Error, Host, Place, RootReset, Target},
            hub::{
                self, CHANGE_CONNECTION, CHANGE_RESET, HubDescriptor, PORT_POWER, PORT_RESET,
                PortStatus, STATUS_ENABLE,
            },
            usb::{
                CONFIGURATION, Configuration, DEVICE, DeviceDescriptor, Setup, Speed,
                is_control_packet,
            },
            xhci::{Controller, area_bytes},
        },
    },
};

rockchip_hal::entry!(main);

/// How long to watch the port.
const WATCH_US: u64 = 120_000_000;
/// How often hubs' ports are polled.
const HUB_POLL_US: u64 = 100_000;
/// The wait after a connection before its reset, as USB 2.0 asks.
const DEBOUNCE_US: u64 = 100_000;
/// How long the port may stay empty before the board unplugs and replugs
/// its CC lines ([`typec::detach`]), and how often it does.
const REDETACH_US: u64 = 5_000_000;
const REDETACHES: u32 = 3;
/// The wait after a reset before the first request.
const RESET_RECOVERY_US: u64 = 10_000;
/// How long a hub's port reset may take.
const HUB_RESET_US: u64 = 500_000;
/// The most devices kept, hubs included.
const MAX_DEVICES: usize = 8;
/// USB's hub class.
const CLASS_HUB: u8 = 9;
/// How long the greeting is offered: the device takes it only once an app
/// has opened the accessory, which may wait for the user to allow it. Each
/// try waits as long as the driver does for a bulk transfer (10 s), so it
/// can run over by that much.
const GREETING_US: u64 = 60_000_000;
/// How long the accessory gets to answer, give or take one 10 s read.
const ANSWER_US: u64 = 20_000_000;
/// What the board says it is.
const IDENTITY: Identity<'static> = Identity {
    manufacturer: "Zomp",
    model: "rockchip-hal",
    description: "rockchip-hal on a Radxa ZERO 3W",
    version: env!("FIRMWARE_VERSION"),
    uri: "https://github.com/zompinc/rockchip-hal",
    serial: "0",
};

/// Where a device hangs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Parent {
    /// A root port.
    Root(u32),
    /// Port `port` of the hub in table entry `hub`.
    Hub { hub: usize, port: u8 },
}

/// A device on the bus.
#[derive(Clone, Copy, Debug)]
struct Device {
    target: Target,
    parent: Parent,
    /// For a hub, how many ports it has; 0 otherwise.
    hub_ports: u8,
}

/// The devices on the bus.
struct Bus {
    devices: [Option<Device>; MAX_DEVICES],
    next_address: u8,
    /// Whether this program has started accessory mode on a device yet.
    accessory_started: bool,
    /// Whether an accessory has echoed the greeting: the program ends.
    accessory_done: bool,
}

impl Bus {
    fn child(&self, parent: Parent) -> Option<usize> {
        self.devices
            .iter()
            .position(|d| d.is_some_and(|d| d.parent == parent))
    }

    /// Forgets the device in entry `index` and everything behind it.
    fn remove<H: Host>(&mut self, hc: &mut H, uart: &mut Uart2, index: usize) {
        if let Some(device) = self.devices[index].take() {
            for port in 1..=device.hub_ports {
                if let Some(child) = self.child(Parent::Hub { hub: index, port }) {
                    self.remove(hc, uart, child);
                }
            }
            hc.release(&device.target);
            writeln!(uart, "usb-host: {}: gone", Where(device.parent)).ok();
        }
    }
}

/// A parent, printed as a place on the bus.
struct Where(Parent);

impl core::fmt::Display for Where {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.0 {
            Parent::Root(port) => write!(f, "port {port}"),
            Parent::Hub { hub, port } => write!(f, "hub {hub} port {port}"),
        }
    }
}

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
    // The host port's CC pins say "device" until the USB-C controller is
    // told otherwise; a hub or a phone then waits for, or becomes, the host.
    match typec::source() {
        Ok(id) => writeln!(uart, "usb-host: USB-C controller {id:#04x}: source").ok(),
        Err(e) => writeln!(uart, "usb-host: USB-C controller: {e:?}").ok(),
    };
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

    let mut bus = Bus {
        devices: [None; MAX_DEVICES],
        next_address: 1,
        accessory_started: false,
        accessory_done: false,
    };
    let until = timer::now_us() + WATCH_US;
    let mut next_hub_poll = 0;
    let mut detaches = 0;
    let mut next_detach = timer::now_us() + REDETACH_US;
    while timer::now_us() < until && !bus.accessory_done {
        // Nothing set up yet: a phone that came up as the host, or whose
        // device side never answered, gets another unplug and attach.
        if bus.devices.iter().all(Option::is_none)
            && !bus.accessory_started
            && detaches < REDETACHES
            && timer::now_us() >= next_detach
        {
            detaches += 1;
            writeln!(
                uart,
                "usb-host: nothing on the port: detach {detaches}/{REDETACHES}"
            )
            .ok();
            if let Err(e) = typec::detach() {
                writeln!(uart, "usb-host: USB-C controller: {e:?}").ok();
            }
            next_detach = timer::now_us() + REDETACH_US;
        }
        for port in 0..root_ports {
            watch_root_port(&mut hc, &mut uart, &mut bus, port);
        }
        if timer::now_us() >= next_hub_poll {
            next_hub_poll = timer::now_us() + HUB_POLL_US;
            for index in 0..MAX_DEVICES {
                if let Some(device) = bus.devices[index].filter(|d| d.hub_ports > 0) {
                    for port in 1..=device.hub_ports {
                        if let Err(e) = watch_hub_port(&mut hc, &mut uart, &mut bus, index, port) {
                            writeln!(uart, "usb-host: hub {index} port {port}: {e:?}").ok();
                        }
                    }
                }
            }
        }
        timer::delay_us(10_000);
    }
    for index in 0..MAX_DEVICES {
        bus.remove(&mut hc, &mut uart, index);
    }
    let stopped = hc.shutdown().map(|_| ()).map_err(|_| ());
    writeln!(uart, "usb-host: done, stop {stopped:?}").ok();
    end();
}

/// Enumerates what was plugged into root port `port`, and forgets what was
/// unplugged.
fn watch_root_port<H: Host>(hc: &mut H, uart: &mut Uart2, bus: &mut Bus, port: u32) {
    let parent = Parent::Root(port);
    let status = hc.root_port(port);
    match (status.connected, bus.child(parent)) {
        (true, None) => {
            timer::delay_us(DEBOUNCE_US);
            match hc.reset_root_port(port) {
                RootReset::Ready(speed) => {
                    hc.clear_root_changes(port);
                    writeln!(uart, "usb-host: port {port}: {speed:?} speed").ok();
                    let place = Place {
                        root_port: port,
                        route: 0,
                        speed,
                        translator: None,
                    };
                    if let Err(e) = enumerate(hc, uart, bus, parent, &place) {
                        writeln!(uart, "usb-host: port {port}: failed: {e:?}").ok();
                        // Not again until it is unplugged and plugged in.
                        wait_for_unplug(hc, port);
                    }
                }
                other => {
                    writeln!(uart, "usb-host: port {port}: reset: {other:?}").ok();
                    wait_for_unplug(hc, port);
                }
            }
        }
        // Gone, or gone and back since the last look (an Android device
        // started in accessory mode leaves twice): set up afresh next time.
        (_, Some(child)) if !status.connected || status.changed => {
            hc.clear_root_changes(port);
            bus.remove(hc, uart, child);
        }
        _ => {}
    }
}

/// Waits for root port `port` to be empty, at most the watch's length.
fn wait_for_unplug<H: Host>(hc: &mut H, port: u32) {
    let until = timer::now_us() + WATCH_US;
    while hc.root_port(port).connected && timer::now_us() < until {
        timer::delay_us(100_000);
    }
    hc.clear_root_changes(port);
}

/// Polls port `port` of the hub in entry `index`: enumerates what was
/// plugged in, forgets what was unplugged.
fn watch_hub_port<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    bus: &mut Bus,
    index: usize,
    port: u8,
) -> Result<(), Error> {
    let Some(hub_device) = bus.devices[index] else {
        return Ok(());
    };
    let target = hub_device.target;
    let status = port_status(hc, &target, port)?;
    for feature in status.changes() {
        if feature != hub::C_PORT_RESET {
            hc.control(&target, &hub::clear_port_feature(port, feature), Data::None)?;
        }
    }
    let parent = Parent::Hub { hub: index, port };
    if status.change & CHANGE_CONNECTION != 0
        && let Some(child) = bus.child(parent)
    {
        bus.remove(hc, uart, child);
    }
    if !status.connected() || bus.child(parent).is_some() || status.change & CHANGE_CONNECTION == 0
    {
        return Ok(());
    }
    timer::delay_us(DEBOUNCE_US);
    hc.control(
        &target,
        &hub::set_port_feature(port, PORT_RESET),
        Data::None,
    )?;
    let until = timer::now_us() + HUB_RESET_US;
    let mut status = PortStatus::default();
    while timer::now_us() < until {
        timer::delay_us(10_000);
        status = port_status(hc, &target, port)?;
        if status.change & CHANGE_RESET != 0 {
            break;
        }
    }
    hc.control(
        &target,
        &hub::clear_port_feature(port, hub::C_PORT_RESET),
        Data::None,
    )?;
    if status.change & CHANGE_RESET == 0 || status.status & STATUS_ENABLE == 0 {
        writeln!(uart, "usb-host: {}: reset failed", Where(parent)).ok();
        return Ok(());
    }
    timer::delay_us(RESET_RECOVERY_US);
    let speed = status.speed();
    // A full- or low-speed device goes through the nearest high-speed hub's
    // transaction translator: this one's, or the one it is itself behind.
    let translator = if speed == Speed::High {
        None
    } else if target.speed == Speed::High {
        Some((target.handle(), port))
    } else {
        target.translator
    };
    // The route gains this hub's port in the tier below the hub's own.
    let tier = (u32::BITS - target.route.leading_zeros()).div_ceil(4);
    let place = Place {
        root_port: target.root_port,
        route: target.route | (u32::from(port.min(15)) << (4 * tier.min(4))),
        speed,
        translator,
    };
    if let Err(e) = enumerate(hc, uart, bus, parent, &place) {
        writeln!(uart, "usb-host: {}: failed: {e:?}", Where(parent)).ok();
    }
    Ok(())
}

fn port_status<H: Host>(hc: &mut H, target: &Target, port: u8) -> Result<PortStatus, Error> {
    let mut bytes = [0u8; 4];
    hc.control(target, &hub::get_port_status(port), Data::In(&mut bytes))?;
    PortStatus::parse(&bytes).ok_or(Error::TooLong)
}

/// Addresses the device at `place` and reads what it is. A hub it sets up
/// and keeps; an Android device it asks for accessory mode; a device in
/// accessory mode it talks to. It keeps every device, so an unplug is
/// noticed and a port is not enumerated twice.
fn enumerate<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    bus: &mut Bus,
    parent: Parent,
    place: &Place,
) -> Result<(), Error> {
    let Some(slot) = bus.devices.iter().position(Option::is_none) else {
        writeln!(
            uart,
            "usb-host: {}: no room for another device",
            Where(parent)
        )
        .ok();
        return Ok(());
    };
    let mut target = hc.open(place)?;
    let result = set_up(hc, uart, bus, slot, parent, &mut target);
    if result.is_err() {
        hc.release(&target);
    }
    result
}

fn set_up<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    bus: &mut Bus,
    slot: usize,
    parent: Parent,
    target: &mut Target,
) -> Result<(), Error> {
    let mut bytes = [0u8; 18];
    hc.control(
        target,
        &Setup::get_descriptor(DEVICE, 0, 0, 8),
        Data::In(&mut bytes[..8]),
    )?;
    let max_packet = if is_control_packet(bytes[7]) {
        u16::from(bytes[7])
    } else {
        64
    };
    let address = bus.next_address;
    bus.next_address = bus.next_address % 127 + 1;
    hc.assign(target, address, max_packet)?;
    let got = hc.control(
        target,
        &Setup::get_descriptor(DEVICE, 0, 0, 18),
        Data::In(&mut bytes),
    )?;
    let d = DeviceDescriptor::parse(&bytes[..got]).ok_or(Error::TooLong)?;
    writeln!(
        uart,
        "usb-host: {}: {:?} device {:04x}:{:04x}, class {:#04x}",
        Where(parent),
        target.speed,
        d.vendor,
        d.product,
        d.class
    )
    .ok();
    let configuration = read_configuration(hc, target)?;
    for i in configuration.interfaces() {
        writeln!(
            uart,
            "usb-host:   interface {}: class {:#04x}/{:#04x}/{:#04x}, bulk in {:?} out {:?}, \
             interrupt in {:?}",
            i.number, i.class, i.subclass, i.protocol, i.bulk_in, i.bulk_out, i.interrupt_in
        )
        .ok();
    }
    let is_hub = d.class == CLASS_HUB
        || configuration
            .interfaces()
            .iter()
            .any(|i| i.class == CLASS_HUB);
    let mut device = Device {
        target: *target,
        parent,
        hub_ports: 0,
    };
    if is_hub {
        hc.control(
            target,
            &Setup::set_configuration(configuration.value),
            Data::None,
        )?;
        device.hub_ports = set_up_hub(hc, target)?;
        writeln!(
            uart,
            "usb-host: {}: hub {slot}, {} ports",
            Where(parent),
            device.hub_ports
        )
        .ok();
    } else if aoa::is_accessory(d.vendor, d.product) && bus.accessory_started {
        bus.accessory_done = accessory(hc, uart, target, &configuration)?;
    } else {
        // A device already in accessory mode was left so by an earlier run
        // (VBUS never drops, so it never sees an unplug), and its app may
        // still hold that session: start accessory mode afresh, which the
        // accessory function also answers.
        bus.accessory_started |= ask_for_accessory_mode(hc, uart, target)?;
    }
    bus.devices[slot] = Some(device);
    Ok(())
}

fn read_configuration<H: Host>(hc: &mut H, target: &Target) -> Result<Configuration, Error> {
    let mut bytes = [0u8; 512];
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
    Configuration::parse(&bytes[..got]).ok_or(Error::TooLong)
}

/// Tells the controller the device is a hub and powers its ports: how many
/// it has.
fn set_up_hub<H: Host>(hc: &mut H, target: &Target) -> Result<u8, Error> {
    let mut bytes = [0u8; 8];
    let got = hc.control(target, &hub::get_hub_descriptor(8), Data::In(&mut bytes))?;
    let descriptor = HubDescriptor::parse(&bytes[..got]).ok_or(Error::TooLong)?;
    hc.set_hub(target, descriptor.ports, descriptor.think_time)?;
    for port in 1..=descriptor.ports {
        hc.control(target, &hub::set_port_feature(port, PORT_POWER), Data::None)?;
    }
    timer::delay_us(u64::from(descriptor.power_good_ms) * 1_000 + DEBOUNCE_US);
    Ok(descriptor.ports)
}

/// Asks the device which AOA version it speaks; if any, sends the identity
/// and starts accessory mode, after which it leaves the bus and comes back.
/// Returns whether it started it.
fn ask_for_accessory_mode<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    target: &Target,
) -> Result<bool, Error> {
    let mut version = [0u8; 2];
    match hc.control(target, &setup(aoa::GET_PROTOCOL, 2), Data::In(&mut version)) {
        Ok(2) if u16::from_le_bytes(version) >= 1 => {}
        _ => return Ok(false),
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
    Ok(true)
}

/// Talks to a device in accessory mode: configures it, writes a greeting to
/// its bulk OUT endpoint and prints the first answer. Returns whether the
/// exchange ran to the end; a device already in accessory mode when started
/// again leaves the bus twice, and the link to the first comeback is lost.
fn accessory<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    target: &Target,
    configuration: &Configuration,
) -> Result<bool, Error> {
    let Some((inward, outward)) = configuration
        .interfaces()
        .iter()
        .find_map(|i| Some((i.bulk_in?, i.bulk_out?)))
    else {
        writeln!(uart, "usb-host: accessory: no bulk pair").ok();
        return Ok(false);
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
    let until = timer::now_us() + GREETING_US;
    let sent = loop {
        let sent = hc.bulk(pair, Data::Out(b"hello from rockchip-hal\n"));
        if sent != Err(Error::Timeout) || timer::now_us() >= until {
            break sent;
        }
    };
    writeln!(uart, "usb-host: accessory: sent {sent:?}").ok();
    let mut buffer = [0u8; 512];
    let until = timer::now_us() + ANSWER_US;
    while timer::now_us() < until {
        match hc.bulk(pair, Data::In(&mut buffer)) {
            Ok(n) => {
                let text = core::str::from_utf8(&buffer[..n]).unwrap_or("(not UTF-8)");
                writeln!(uart, "usb-host: accessory: got {n} bytes: {text}").ok();
                break;
            }
            Err(Error::Timeout) => {}
            Err(e) => {
                writeln!(uart, "usb-host: accessory: lost: {e:?}").ok();
                hc.close_bulk(pair);
                return Ok(false);
            }
        }
    }
    hc.close_bulk(pair);
    writeln!(uart, "usb-host: accessory: done").ok();
    Ok(true)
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
