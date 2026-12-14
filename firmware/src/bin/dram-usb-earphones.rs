//! USB audio earphones on the host port (the ZERO 3W's second USB-C port):
//! the call recorder's headset, driven as a USB Audio 2.0 host through
//! ferrix's xHCI driver and [`rockchip_hal::uac`].
//!
//! The program waits for a device on the port, enumerates it, and reads its
//! audio streams from the configuration. It sets each stream's clock to
//! 48 kHz, unmutes it, opens its isochronous endpoint and selects its
//! alternate setting. For 20 s it then plays a 1 kHz tone at -30 dBFS into
//! the earpiece and reads the microphone. Each second it prints the
//! packets each way, the intervals missed, and the microphone's peak, RMS
//! and mean (its DC offset), in 16-bit counts.
//!
//! Both streams are synchronous, so the board's own frames pace them: six
//! frames each microframe at 48 kHz, no feedback. Console lines go out
//! between packets ([`Backlog`]): the earpiece's queue holds 4 ms.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    loader, mmu, timer, typec,
    uac::{self, Headset, Stream},
    uart::{Backlog, CONSOLE_BAUD, Uart2},
    usb_host::{
        self, Timer, Uncached, Xhci,
        ferrix_usb_host::{
            Parts,
            host::{Data, Endpoint, Error, Host, Place, RootReset, Target},
            usb::{
                CONFIGURATION, Configuration, DEVICE, DeviceDescriptor, Setup, is_control_packet,
            },
            xhci::{Controller, area_bytes},
        },
    },
};

rockchip_hal::entry!(main);

/// How long to wait for the earphones.
const WAIT_US: u64 = 20_000_000;
/// How long to play and listen.
const RUN_US: u64 = 20_000_000;
const REPORT_US: u64 = 1_000_000;
/// The wait after a connection before its reset, as USB 2.0 asks.
const DEBOUNCE_US: u64 = 100_000;
/// The sampling rate both streams run at.
const RATE: u32 = 48_000;
/// Earpiece packets kept queued: 4 ms at one a microframe.
const EARPIECE_QUEUED: usize = 32;
/// One period of 1 kHz at 48 kHz, at -30 dBFS (1036 of 32767).
const TONE: [i16; 48] = [
    0, 135, 268, 396, 518, 631, 733, 822, 897, 957, 1001, 1027, 1036, 1027, 1001, 957, 897, 822,
    733, 631, 518, 396, 268, 135, 0, -135, -268, -396, -518, -631, -733, -822, -897, -957, -1001,
    -1027, -1036, -1027, -1001, -957, -897, -822, -733, -631, -518, -396, -268, -135,
];

/// The microphone's samples over one report.
#[derive(Default)]
struct Level {
    samples: u64,
    peak: u16,
    sum: i64,
    squares: u64,
}

impl Level {
    fn add(&mut self, sample: i16) {
        self.samples += 1;
        self.peak = self.peak.max(sample.unsigned_abs());
        self.sum += i64::from(sample);
        self.squares += u64::from(sample.unsigned_abs()).pow(2);
    }

    fn rms(&self) -> u64 {
        if self.samples == 0 {
            return 0;
        }
        (self.squares / self.samples).isqrt()
    }

    fn mean(&self) -> i64 {
        if self.samples == 0 {
            return 0;
        }
        self.sum / i64::try_from(self.samples).unwrap_or(1)
    }
}

fn main() -> ! {
    timer::init();
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} usb-earphones: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();
    match typec::source() {
        Ok(id) => writeln!(uart, "usb-earphones: USB-C controller {id:#04x}: source").ok(),
        Err(e) => writeln!(uart, "usb-earphones: USB-C controller: {e:?}").ok(),
    };
    usb_host::power_up();
    let Some(bytes) = area_bytes(&Xhci) else {
        fail(&mut uart, "too many scratchpad pages");
    };
    let Some(memory) = Uncached::take(bytes) else {
        fail(&mut uart, "its memory does not fit");
    };
    let parts = Parts {
        registers: Xhci,
        memory,
        clock: Timer,
    };
    let mut hc = match Controller::start(parts) {
        Ok(c) => c,
        Err((error, _)) => {
            writeln!(uart, "usb-earphones: failed: {error:?}").ok();
            end();
        }
    };
    let Some((target, headset)) = find(&mut hc, &mut uart) else {
        fail(&mut uart, "no headset on the port");
    };
    match stream(&mut hc, &mut uart, &target, &headset) {
        Ok(()) => {}
        Err(e) => {
            writeln!(uart, "usb-earphones: failed: {e:?}").ok();
        }
    }
    hc.release(&target);
    let stopped = hc.shutdown().map(|_| ()).map_err(|_| ());
    writeln!(uart, "usb-earphones: done, stop {stopped:?}").ok();
    end();
}

/// Wait for a device on a root port, enumerate it, and read its audio.
fn find<H: Host>(hc: &mut H, uart: &mut Uart2) -> Option<(Target, Headset)> {
    let until = timer::now_us() + WAIT_US;
    let port = loop {
        if let Some(port) = (0..hc.ports()).find(|&port| hc.root_port(port).connected) {
            break port;
        }
        if timer::now_us() >= until {
            return None;
        }
        timer::delay_us(10_000);
    };
    timer::delay_us(DEBOUNCE_US);
    let RootReset::Ready(speed) = hc.reset_root_port(port) else {
        writeln!(uart, "usb-earphones: port {port}: reset failed").ok();
        return None;
    };
    hc.clear_root_changes(port);
    let place = Place {
        root_port: port,
        route: 0,
        speed,
        translator: None,
    };
    let mut target = hc.open(&place).ok()?;
    match enumerate(hc, uart, &mut target) {
        Ok(found) => Some((target, found?)),
        Err(e) => {
            writeln!(uart, "usb-earphones: port {port}: failed: {e:?}").ok();
            hc.release(&target);
            None
        }
    }
}

fn enumerate<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    target: &mut Target,
) -> Result<Option<Headset>, Error> {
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
    hc.assign(target, 1, max_packet)?;
    let got = hc.control(
        target,
        &Setup::get_descriptor(DEVICE, 0, 0, 18),
        Data::In(&mut bytes),
    )?;
    let d = DeviceDescriptor::parse(&bytes[..got]).ok_or(Error::TooLong)?;
    writeln!(
        uart,
        "usb-earphones: {:?} device {:04x}:{:04x}",
        target.speed, d.vendor, d.product
    )
    .ok();
    let mut config = [0u8; 1024];
    let got = hc.control(
        target,
        &Setup::get_descriptor(CONFIGURATION, 0, 0, 9),
        Data::In(&mut config[..9]),
    )?;
    let total = Configuration::total_length(&config[..got])
        .map_or(9, usize::from)
        .min(config.len());
    let got = hc.control(
        target,
        &Setup::get_descriptor(CONFIGURATION, 0, 0, u16::try_from(total).unwrap_or(9)),
        Data::In(&mut config[..total]),
    )?;
    let value = Configuration::parse(&config[..got]).map_or(1, |c| c.value);
    let Some(headset) = Headset::parse(&config[..got]) else {
        writeln!(uart, "usb-earphones: no audio streams").ok();
        return Ok(None);
    };
    for (name, stream) in [
        ("microphone", headset.microphone),
        ("earpiece", headset.earpiece),
    ] {
        if let Some(s) = stream {
            writeln!(
                uart,
                "usb-earphones: {name}: interface {} alt {}, endpoint {:#04x} of {} bytes, \
                 {} channels of {} bits, clock {}, unit {:?}",
                s.interface,
                s.alternate,
                s.endpoint,
                s.max_packet,
                s.channels,
                s.bits,
                s.clock,
                s.feature_unit
            )
            .ok();
        }
    }
    hc.control(target, &Setup::set_configuration(value), Data::None)?;
    Ok(Some(headset))
}

/// Set a stream's clock to [`RATE`] and unmute it; say what the clock
/// reads back.
fn prepare<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    target: &Target,
    control: u8,
    stream: &Stream,
) -> Result<(), Error> {
    hc.control(
        target,
        &setup(uac::set_sample_rate(control, stream.clock), 4),
        Data::Out(&RATE.to_le_bytes()),
    )?;
    let mut rate = [0u8; 4];
    hc.control(
        target,
        &setup(uac::get_sample_rate(control, stream.clock), 4),
        Data::In(&mut rate),
    )?;
    writeln!(
        uart,
        "usb-earphones: clock {} at {} Hz",
        stream.clock,
        u32::from_le_bytes(rate)
    )
    .ok();
    if let Some(unit) = stream.feature_unit {
        hc.control(
            target,
            &setup(uac::set_mute(control, unit), 1),
            Data::Out(&[0]),
        )?;
    }
    Ok(())
}

fn endpoint(stream: &Stream) -> Endpoint {
    Endpoint {
        number: stream.endpoint & 0x0F,
        max_packet: stream.max_packet,
        interval: stream.interval,
    }
}

#[allow(clippy::too_many_lines, reason = "one program's loop, as the others")]
fn stream<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    target: &Target,
    headset: &Headset,
) -> Result<(), Error> {
    let (Some(microphone), Some(earpiece)) = (headset.microphone, headset.earpiece) else {
        writeln!(uart, "usb-earphones: not a headset: it needs both ways").ok();
        return Ok(());
    };
    prepare(hc, uart, target, headset.control, &microphone)?;
    prepare(hc, uart, target, headset.control, &earpiece)?;
    let mic = hc.open_iso(target, &endpoint(&microphone), true)?;
    let ear = hc.open_iso(target, &endpoint(&earpiece), false)?;
    hc.control(
        target,
        &setup(
            uac::set_interface(microphone.interface, microphone.alternate),
            0,
        ),
        Data::None,
    )?;
    hc.control(
        target,
        &setup(
            uac::set_interface(earpiece.interface, earpiece.alternate),
            0,
        ),
        Data::None,
    )?;
    writeln!(uart, "usb-earphones: streaming").ok();

    let frames = earpiece.frames_per_interval(RATE) as usize;
    let frame_bytes = earpiece.frame_bytes();
    let channels = usize::from(earpiece.channels);
    let mut console = Backlog::new();
    let mut tone = 0;
    let (mut said, mut heard, mut empty) = (0u32, 0u32, 0u32);
    let mut level = Level::default();
    let mut packet = [0u8; 64];
    let mut next_report = timer::now_us() + REPORT_US;
    let end = timer::now_us() + RUN_US;
    let mut result = Ok(());
    while timer::now_us() < end {
        if let Err(e) = hc.service(|_| {}) {
            result = Err(e);
            break;
        }
        // The earpiece: the tone in both channels.
        while hc.iso_queued(ear) < EARPIECE_QUEUED {
            let bytes = frames * frame_bytes;
            for frame in packet[..bytes].chunks_exact_mut(frame_bytes) {
                let sample = TONE[tone].to_le_bytes();
                tone = (tone + 1) % TONE.len();
                for channel in frame.chunks_exact_mut(frame_bytes / channels) {
                    channel[..2].copy_from_slice(&sample);
                }
            }
            if !hc.iso_write(ear, &packet[..bytes]) {
                break;
            }
            said += 1;
        }
        // The microphone.
        while let Some(length) = hc.iso_read(mic, &mut packet) {
            heard += 1;
            empty += u32::from(length == 0);
            for &sample in packet[..length].as_chunks::<2>().0 {
                level.add(i16::from_le_bytes(sample));
            }
        }
        console.drain(uart);
        if timer::now_us() >= next_report {
            next_report += REPORT_US;
            writeln!(
                console,
                "usb-earphones: said {said}, heard {heard} ({empty} empty), missed out {} in {}, \
                 mic peak {} rms {} mean {}",
                hc.iso_missed(ear),
                hc.iso_missed(mic),
                level.peak,
                level.rms(),
                level.mean(),
            )
            .ok();
            level = Level::default();
        }
    }
    hc.control(
        target,
        &setup(uac::set_interface(microphone.interface, 0), 0),
        Data::None,
    )
    .ok();
    hc.control(
        target,
        &setup(uac::set_interface(earpiece.interface, 0), 0),
        Data::None,
    )
    .ok();
    hc.close_iso(mic);
    hc.close_iso(ear);
    console.finish(uart);
    if console.dropped() > 0 {
        writeln!(
            uart,
            "usb-earphones: {} console bytes dropped",
            console.dropped()
        )
        .ok();
    }
    writeln!(uart, "usb-earphones: said {said}, heard {heard}").ok();
    result
}

fn setup(r: uac::Request, length: u16) -> Setup {
    Setup {
        request_type: r.request_type,
        request: r.request,
        value: r.value,
        index: r.index,
        length,
    }
}

fn fail(uart: &mut Uart2, why: &str) -> ! {
    writeln!(uart, "usb-earphones: failed: {why}").ok();
    end();
}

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
